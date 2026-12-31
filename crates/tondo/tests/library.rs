//! Libraries for C (toolchain 7.7): `tondo build --library` writes a
//! shared and a static library and their header, which a C program
//! compiles and links with the system's C compiler, or loads as it runs,
//! and calls from its threads.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

const LIBRARY: &str = r#"import std.console
import std.ffi
import std.time

/// A point of the plane.
pub extern type Point = {
    x: Float
    y: Float
}

/// The words of `text`, separated by spaces.
pub extern fn words_count(text: ffi.CString): ffi.CSize {
    UInt64(unsafe { ffi.fromCString(text) }.split(" ").length()) ?? 0u64
}

/// The distance between two points.
pub extern fn words_distance(a: Point, b: Point): Float {
    let (dx, dy) = (a.x - b.x, a.y - b.y)
    (dx * dx + dy * dy).checkedSqrt() ?? 0.0
}

/// Calls `visit` with each number from 1 to `count`.
pub extern fn words_each(count: ffi.CInt, visit: extern fn(ffi.CInt): Unit) {
    for i in 1..=count {
        unsafe { visit(i) }
    }
}

/// The sum of 1 to `n`, made by a task after a pause.
pub extern fn words_sum(n: Int64): Int64 {
    let job = spawn total(n)
    job.wait()
}

pub extern fn words_hello(name: ffi.CString) {
    console.println("hello, {unsafe { ffi.fromCString(name) }}")
}

/// Writes `text` with dashes for its spaces into `out`, which holds
/// `capacity` bytes, and gives its length.
pub extern fn words_dashed(text: ffi.CString, out: Pointer[ffi.CChar], capacity: ffi.CSize): ffi.CSize {
    let bytes = unsafe { ffi.fromCString(text) }.replace(" ", "-").bytes()
    let room = Int(capacity) ?? 0
    if room > 0 {
        let fits = bytes.length().min(room - 1)
        unsafe {
            for index in 0..fits {
                out.offset(index).write(bytes[index])
            }
            out.offset(fits).write(Byte(0u8))
        }
    }
    UInt64(bytes.length()) ?? 0u64
}

/// Calls `each` with each word of `text`.
pub extern fn words_split(text: ffi.CString, each: extern fn(ffi.CString): Unit) {
    for word in unsafe { ffi.fromCString(text) }.split(" ") {
        unsafe { each(word) }
    }
}

fn total(n: Int64): Int64 {
    time.sleep(time.milliseconds(2))
    var sum = 0
    for i in 1..=n {
        sum = sum + i
    }
    sum
}
"#;

const PROGRAM: &str = r#"#include <pthread.h>
#include <stdio.h>
#include "words.h"

static void show(int i) { printf("visit %d\n", i); }

static void word(const char *w) { printf("word %s\n", w); }

static void *work(void *arg) {
    long id = (long)arg;
    size_t words = 0;
    for (int i = 0; i < 1000; i++) words += words_count("a b c");
    long long sum = words_sum(100);
    return (void *)(long)(words == 3000 && sum == 5050);
}

int main(void) {
    setvbuf(stdout, NULL, _IONBF, 0);
    printf("count %zu\n", words_count("one two three"));
    Point a = {0, 0}, b = {3, 4};
    printf("distance %g\n", words_distance(a, b));
    words_each(2, show);
    words_hello("C");
    char dashed[16];
    printf("dashed %zu %s\n", words_dashed("a b c", dashed, sizeof dashed), dashed);
    words_split("x y", word);
    pthread_t threads[4];
    for (long i = 0; i < 4; i++) pthread_create(&threads[i], NULL, work, (void *)i);
    int right = 0;
    for (int i = 0; i < 4; i++) {
        void *result;
        pthread_join(threads[i], &result);
        right += (int)(long)result;
    }
    printf("threads %d\n", right);
    return 0;
}
"#;

fn tondo(dir: &Path, args: &[&str]) -> std::process::Output {
    common::command(env!("CARGO_BIN_EXE_tondo")).args(args).current_dir(dir).output().unwrap()
}

fn project(name: &str, source: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("library").join(name);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src").join(format!("{name}.to")), source).unwrap();
    dir
}

#[test]
fn a_c_program_calls_a_library() {
    let dir = project("words", LIBRARY);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    let said = String::from_utf8_lossy(&built.stdout).into_owned();
    assert!(built.status.success(), "{said}{}", String::from_utf8_lossy(&built.stderr));
    let header = std::fs::read_to_string(dir.join("out/words.h")).unwrap();
    for declaration in [
        "typedef struct Point Point;",
        "/** The words of `text`, separated by spaces. */\nsize_t words_count(const char *text);",
        "double words_distance(Point a, Point b);",
        "void words_each(int count, void (*visit)(int));",
        // A text it reads is const, and a buffer it writes is not.
        "size_t words_dashed(const char *text, char *out, size_t capacity);",
        "void words_split(const char *text, void (*each)(const char *));",
    ] {
        assert!(header.contains(declaration), "{declaration} in\n{header}");
    }
    // The lines the build prints link it, shared or static.
    std::fs::write(dir.join("app.c"), PROGRAM).unwrap();
    for (prefix, program) in
        [("Link the shared library: cc app.c ", "shared"), ("or the static one: cc app.c ", "static")]
    {
        let line = said.lines().find_map(|l| l.strip_prefix(prefix)).unwrap();
        let compiled = common::command("cc")
            .args(["app.c", "-Iout", "-Werror=incompatible-pointer-types", "-o", program])
            .args(line.split(' '))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
        let run = common::command(dir.join(program)).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            "count 3\ndistance 5\nvisit 1\nvisit 2\nhello, C\ndashed 5 a-b-c\nword x\nword y\nthreads 4\n",
            "{program}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
    // A program that loads it when it runs finds what it publishes, and
    // nothing else.
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libwords.dylib" } else { "out/libwords.so" });
    std::fs::write(dir.join("load.c"), LOADER).unwrap();
    let compiled = common::command("cc").args(["load.c", "-o", "load"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let run = common::command(dir.join("load")).arg(&shared).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "5050 2 hidden\n", "{}", String::from_utf8_lossy(&run.stderr));
}

/// A project of several modules writes its `extern type`s in the header by
/// the names they were declared with, which C takes, and is named after its
/// package, not its directory.
#[test]
fn a_project_of_modules_publishes_its_types_by_their_names() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("library").join("several");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src/text")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"textkit\"\n").unwrap();
    std::fs::write(
        dir.join("src/textkit.to"),
        "import std.ffi\nimport textkit.text\n\npub extern type Stats = {\n    words: ffi.CLong\n}\n\n\
         pub extern fn textkit_stats(input: ffi.CString): Stats {\n    \
         Stats { words: text.words(unsafe { ffi.fromCString(input) }) }\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/text/text.to"),
        "pub fn words(line: String): Int {\n    line.split(\" \").length()\n}\n",
    )
    .unwrap();
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let header = std::fs::read_to_string(dir.join("out/textkit.h")).unwrap();
    for declaration in ["typedef struct Stats Stats;", "struct Stats {", "Stats textkit_stats(const char *input);"] {
        assert!(header.contains(declaration), "{declaration} in\n{header}");
    }
    std::fs::write(
        dir.join("app.c"),
        "#include \"textkit.h\"\n#include <stdio.h>\n\
         int main(void) { printf(\"%ld\\n\", (long)textkit_stats(\"a b c\").words); return 0; }\n",
    )
    .unwrap();
    let rpath = format!("-Wl,-rpath,{}", dir.join("out").display());
    let compiled = common::command("cc")
        .args(["app.c", "-Iout", "-Lout", "-ltextkit", &rpath, "-o", "app"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let run = common::command(dir.join("app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "3\n", "{}", String::from_utf8_lossy(&run.stderr));
}

const LOADER: &str = r#"#include <dlfcn.h>
#include <stdio.h>

int main(int argc, char **argv) {
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!library) {
        printf("%s\n", dlerror());
        return 1;
    }
    long long (*sum)(long long) = (long long (*)(long long))dlsym(library, "words_sum");
    size_t (*count)(const char *) = (size_t (*)(const char *))dlsym(library, "words_count");
    void *runtime = dlsym(library, "tondo_rt_callback");
    printf("%lld %zu %s\n", sum(100), count("x y"), runtime ? "visible" : "hidden");
    return 0;
}
"#;

#[test]
fn a_library_publishes_functions_and_is_checked_and_tested_as_one() {
    let dir = project("empty", "fn helper(): Int {\n    1\n}\n");
    let checked = tondo(&dir, &["check", "--library"]);
    assert!(!checked.status.success());
    assert!(String::from_utf8_lossy(&checked.stderr).contains("E1807"));
    let program = tondo(&dir, &["build"]);
    assert!(String::from_utf8_lossy(&program.stderr).contains("a library for C builds with `--library`"));

    let dir = project("tested", "pub extern fn tested_one(): Int {\n    1\n}\n");
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let test = "import tested\n\ntest one {\n    assert(tested.tested_one() == 1)\n}\n";
    std::fs::write(dir.join("tests/one.to"), test).unwrap();
    assert!(tondo(&dir, &["check", "--library"]).status.success());
    let tested = tondo(&dir, &["test", "--library"]);
    assert!(tested.status.success(), "{}", String::from_utf8_lossy(&tested.stdout));
}

/// A library of a function that calls its host back, inside a task of its
/// own, and of one that does nothing with it.
const SENDS: &str = r#"import std.ffi

/// Calls the host back.
pub extern fn sends_inside(f: extern fn(ffi.CInt), n: ffi.CInt) {
    unsafe { f(n) }
}

/// Twice `n`.
pub extern fn sends_twice(n: ffi.CLong): ffi.CLong {
    n * 2
}

enum Eight[T] {
    Empty
    Full(T, T, T, T, T, T, T, T)
}

fn wide(n: Int): Int {
    let held: Eight[Eight[Eight[Eight[Eight[Eight[Eight[Int]]]]]]] = Eight.Empty
    let under = if n == 0 { 0 } else { wide(n - 1) }
    match held {
        Eight.Empty => under + 1
        _ => 0
    }
}

/// Runs a function whose frame is larger than its stack.
pub extern fn sends_wide(n: Int64): Int64 {
    wide(n)
}
"#;

const SENDER: &str = r#"#include <signal.h>
#include <stdio.h>
#include <string.h>
#include "sends.h"

static volatile sig_atomic_t heard;
static void hears(int signal) { heard = signal; }
static void sends(int signal) { raise(signal); }

int main(int argc, char **argv) {
    if (!strcmp(argv[1], "own")) signal(SIGSEGV, hears);
    if (!strcmp(argv[1], "ignored")) signal(SIGSEGV, SIG_IGN);
    if (sends_twice(21) != 42) return 1;
    if (!strcmp(argv[2], "inside")) sends_inside(sends, SIGSEGV);
    if (!strcmp(argv[2], "outside")) raise(SIGSEGV);
    if (!strcmp(argv[2], "fault")) *(volatile int *)8 = 1;
    if (!strcmp(argv[2], "wide")) printf("%d\n", (int)sends_wide(3));
    printf("went on, heard %d\n", (int)heard);
    return 0;
}
"#;

/// A signal of a fault that was sent to a process with a library in it is
/// its host's, in a task of the library too: its handler hears it, it is
/// ignored where the host ignores it, and with neither it ends the process,
/// as without the library. A real fault of the host's ends it though that
/// signal is ignored, as the system does.
#[test]
fn a_signal_sent_to_the_host_of_a_library_is_the_hosts() {
    use std::os::unix::process::ExitStatusExt;
    let dir = project("sends", SENDS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    let said = String::from_utf8_lossy(&built.stdout).into_owned();
    assert!(built.status.success(), "{said}{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), SENDER).unwrap();
    let line = said.lines().find_map(|line| line.strip_prefix("or the static one: cc app.c ")).unwrap();
    let compiled = common::command("cc")
        .args(["host.c", "-Iout", "-o", "host"])
        .args(line.split(' '))
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let (ended, went_on) = (Some(libc::SIGSEGV), None);
    for (before, how, signal, heard) in [
        ("own", "inside", went_on, libc::SIGSEGV),
        ("own", "outside", went_on, libc::SIGSEGV),
        ("ignored", "inside", went_on, 0),
        ("ignored", "outside", went_on, 0),
        ("ignored", "fault", ended, 0),
        ("none", "inside", ended, 0),
        ("none", "outside", ended, 0),
        ("none", "fault", ended, 0),
    ] {
        // macOS does not say of a signal whether it was sent: one inside a
        // task of the library's is reported as its fault, and a real one that
        // the host ignores comes again and again.
        if cfg!(target_os = "macos") && (how == "inside" || (before, how) == ("ignored", "fault")) {
            continue;
        }
        let child = common::command(dir.join("host"))
            .args([before, how])
            .env("TONDO_DUMP", "off")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let run = common::ended(child, "sends");
        let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert_eq!(run.status.signal(), signal, "{before}, {how}: {stdout}{stderr}");
        let line = if signal.is_none() { format!("went on, heard {heard}\n") } else { String::new() };
        // Under qemu, as the emulated jobs run it, a process that a signal
        // ends has a line of qemu's own, which says so.
        let by_qemu = |line: &str| signal.is_some() && line.starts_with("qemu: uncaught target signal ");
        let stderr: String = stderr.split_inclusive('\n').filter(|line| !by_qemu(line)).collect();
        assert_eq!((&*stdout, &*stderr), (&*line, ""), "{before}, {how}");
    }
    // A fault of the library's own, whose tasks have their stacks: a frame
    // that does not fit in one touches the guard and does not pass it.
    let run = common::command(dir.join("host")).args(["none", "wide"]).env("TONDO_DUMP", "off").output().unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    // macOS gives SIGSEGV for memory that is not there, as in "fault" above,
    // and SIGBUS for what is there and may not be touched, as a guard is.
    let touched = if cfg!(target_os = "macos") { libc::SIGBUS } else { libc::SIGSEGV };
    assert_eq!(run.status.signal(), Some(touched), "{stderr}");
    assert!(stderr.starts_with("fatal: stack overflow: a task used all of its 8 MiB stack\n"), "{stderr}");
}

const ENDS: &str = r#"import std.console
import std.net
import std.time

/// Twice a number.
pub extern fn ends_twice(n: Int64): Int64 {
    n * 2
}

/// Starts tasks that run until the library ends: one sleeps, one waits
/// for connections, one asks the network.
pub extern fn ends_start(): Int64 {
    spawn detached sleeping()
    match net.listen("127.0.0.1", 0) {
        ok(listener) => {
            let port = listener.address().port
            spawn detached accepting(listener)
            port
        }
        err(_) => 0
    }
}

fn sleeping() {
    defer {
        console.println("cleaned")
    }
    for {
        time.sleep(time.milliseconds(5))
    }
}

fn accepting(listener: net.Listener) {
    for {
        match listener.accept() {
            ok(stream) => _ = stream.close()
            err(_) => return
        }
    }
}
"#;

const UNLOADER: &str = r#"#include <dlfcn.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>

static long long (*twice)(long long);

static void *call(void *argument) {
    printf("from a thread %lld\n", twice(4));
    return NULL;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    for (int round = 0; round < 2; round++) {
        void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
        twice = (long long (*)(long long))dlsym(library, "ends_twice");
        long long (*start)(void) = (long long (*)(void))dlsym(library, "ends_start");
        void (*stop)(void) = (void (*)(void))dlsym(library, "ends_stop");
        printf("round %d: %lld, listening %d\n", round, twice(21), start() > 0);
        if (round == 1) {
            pthread_t thread;
            pthread_create(&thread, NULL, call, NULL);
            pthread_join(thread, NULL);
        }
        stop();
        struct sigaction fault;
        sigaction(SIGSEGV, NULL, &fault);
        printf("stopped, the fault's handler %s\n", fault.sa_handler == SIG_DFL ? "the process's" : "the library's");
        if (round == 0) {
            printf("again %lld, listening %d\n", twice(2), start() > 0);
            stop();
            stop();
        }
        dlclose(library);
        printf("%s\n", dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD) ? "loaded" : "unloaded");
    }
    return 0;
}
"#;

/// A library that Tondo built ends with `<name>_stop` (toolchain 7.7):
/// its tasks run their `defer`s, its threads end, the handlers it
/// installed give way, and the system unloads it; a later call starts it
/// again, and a library loaded again starts a new runtime.
#[test]
fn a_library_that_tondo_built_ends_and_unloads() {
    let dir = project("ends", ENDS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let header = std::fs::read_to_string(dir.join("out/ends.h")).unwrap();
    assert!(header.contains("\nvoid ends_stop(void);\n"), "{header}");
    std::fs::write(dir.join("unload.c"), UNLOADER).unwrap();
    let compiled =
        common::command("cc").args(["unload.c", "-o", "unload", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libends.dylib" } else { "out/libends.so" });
    let run = common::command(dir.join("unload")).arg(&shared).output().unwrap();
    // macOS keeps an image with thread-local variables loaded, which the
    // runtime has, and musl never unloads one: there the library ends,
    // stays, and starts again.
    let kept = cfg!(any(target_os = "macos", target_env = "musl"));
    let unloaded = if kept { "loaded" } else { "unloaded" };
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!(
            "round 0: 42, listening 1\ncleaned\nstopped, the fault's handler the process's\nagain 4, listening 1\ncleaned\n{unloaded}\n\
             round 1: 42, listening 1\nfrom a thread 8\ncleaned\nstopped, the fault's handler the process's\n{unloaded}\n"
        ),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
    // A program of Tondo ends it before it unloads it, by itself when the
    // last holder goes or when it closes it.
    let host = project("endsHost", "");
    std::fs::remove_file(host.join("src/endsHost.to")).unwrap();
    std::fs::write(host.join("src/main.to"), ENDS_HOST).unwrap();
    let built = tondo(&host, &["build", "--output", "host"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let no_load = if cfg!(target_os = "macos") { "16" } else { "4" };
    let run = common::command(host.join("host")).arg(&shared).arg(no_load).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!(
            "cleaned\nlistening true, loaded {kept}\ncleaned\nlistening true, loaded {kept}\n10\nclosed, loaded {kept}\n"
        ),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
const RETURNS: &str = r#"
pub extern fn returns_twice(n: Int64): Int64 {
    let job = spawn doubled(n)
    job.wait()
}

fn doubled(n: Int64): Int64 {
    n * 2
}
"#;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
const RETURNS_HOST: &str = r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <unistd.h>

enum { CALLERS = 4, LIVES = 50 };
static void *library;
static long long (*twice)(long long);
static pthread_barrier_t turn;
static volatile sig_atomic_t came;

static void comes(int number) {
    (void)number;
    __atomic_add_fetch(&came, 1, __ATOMIC_SEQ_CST);
}

// Of the process, in MB: its addresses, and what is resident of them.
static void memory(long is[2]) {
    long page = sysconf(_SC_PAGESIZE);
    FILE *file = fopen("/proc/self/statm", "r");
    if (fscanf(file, "%ld %ld", &is[0], &is[1]) != 2) printf("no memory\\n");
    fclose(file);
    for (int each = 0; each < 2; each++) is[each] = is[each] * page >> 20;
}

static void *loads(void *path) {
    library = dlopen(path, RTLD_NOW | RTLD_LOCAL);
    twice = (long long (*)(long long))dlsym(library, "returns_twice");
    return 0;
}

static void *unloads(void *path) {
    ((void (*)(void))dlsym(library, "returns_stop"))();
    dlclose(library);
    if (dlopen(path, RTLD_NOW | RTLD_NOLOAD)) printf("still loaded\n");
    return 0;
}

// A thread that calls every copy and outlives each, on whose stack for signals one comes.
static void *calls(void *wrong) {
    for (int life = 0; life < LIVES; life++) {
        pthread_barrier_wait(&turn);
        if (twice(life) != 2 * life) *(int *)wrong = 1;
        pthread_barrier_wait(&turn);
        pthread_barrier_wait(&turn);
        raise(SIGUSR2);
    }
    return 0;
}

static void on_a_thread(void *(*what)(void *), void *path) {
    pthread_t thread;
    pthread_create(&thread, 0, what, path);
    pthread_join(thread, 0);
}

int main(int count, char **arguments) {
    (void)count;
    pthread_t callers[CALLERS];
    int wrong = 0;
    long before[2], after[2];
    struct sigaction action = {.sa_handler = comes, .sa_flags = SA_ONSTACK};
    sigaction(SIGUSR2, &action, 0);
    pthread_barrier_init(&turn, 0, CALLERS + 1);
    for (int each = 0; each < CALLERS; each++) pthread_create(&callers[each], 0, calls, &wrong);
    for (int life = 0; life < LIVES; life++) {
        if (life == 4) memory(before);
        // The thread that loads it, the one that ends it, or both, are gone or another.
        if (life & 1) on_a_thread(loads, arguments[1]); else loads(arguments[1]);
        pthread_barrier_wait(&turn);
        pthread_barrier_wait(&turn);
        if (life & 2) on_a_thread(unloads, arguments[1]); else unloads(arguments[1]);
        pthread_barrier_wait(&turn);
    }
    for (int each = 0; each < CALLERS; each++) pthread_join(callers[each], 0);
    memory(after);
    // A copy that keeps its memory leaves a gigabyte of addresses, and 1 MB at the least.
    if (after[0] - before[0] > 10 * 1024 || after[1] - before[1] > 10)
        printf("%d lives left %ld MB, %ld resident\n", LIVES - 4, after[0] - before[0], after[1] - before[1]);
    printf("wrong %d, signals %d\n", wrong, came);
    // One that is ended and stays goes with the process, and so does one that is not.
    loads(arguments[1]);
    twice(1);
    ((void (*)(void))dlsym(library, "returns_stop"))();
    printf("again %lld\n", twice(21));
    if (count > 2) ((void (*)(void))dlsym(library, "returns_stop"))();
    return 0;
}
"#;

/// A library gives its memory back as it is unloaded, whichever thread of its host loads
/// it, calls it or ends it, and those that called it go on; one that the process ends
/// with, ended or not, ends as well.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn a_library_gives_its_memory_back_as_it_is_unloaded() {
    let dir = project("returns", RETURNS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), RETURNS_HOST).unwrap();
    let compiled =
        common::command("cc").args(["host.c", "-o", "host", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    for ended in [None, Some("ended")] {
        let run = common::command(dir.join("host")).arg(dir.join("out/libreturns.so")).args(ended).output().unwrap();
        let said = String::from_utf8_lossy(&run.stdout);
        assert_eq!(said, "wrong 0, signals 200\nagain 42\n", "{ended:?}: {}", String::from_utf8_lossy(&run.stderr));
        assert!(run.status.success(), "{ended:?}: {:?}", run.status);
    }
}

/// A host linked with the library of `RETURNS`, whose `main` ends it and returns while what
/// else called it still lives: eight threads that nobody waits for, or those of `LAST`,
/// which is told whether its thread calls the library once more.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const LEFT_HOST: &str = r#"#include <pthread.h>
#include <semaphore.h>
#include <stdio.h>
#include "out/left.h"

void last_starts(long long (*call)(void), int again);
static sem_t called, over;

static long long calls(void) { return left_twice(21); }

static void *works(void *unused) {
    calls();
    sem_post(&called);
    while (sem_wait(&over)) {}
    return unused;
}

int main(int count, char **arguments) {
    sem_init(&called, 0, 0);
    sem_init(&over, 0, 0);
    for (int each = 0; count == 1 && each < 8; each++) {
        pthread_t thread;
        pthread_create(&thread, 0, works, 0);
        pthread_detach(thread);
        while (sem_wait(&called)) {}
    }
    if (count > 1) last_starts(calls, arguments[1][0] == 'c');
    left_stop();
    puts("done");
    for (int each = 0; each < 8; each++) sem_post(&over);
    return 0;
}
"#;

/// Another library of that host's, which ends after Tondo's: its destructor lets its thread
/// go on, and waits for it, as a pool of threads does.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const LAST: &str = r#"#include <pthread.h>
#include <semaphore.h>
#include <stdio.h>

static pthread_t thread;
static sem_t called, over;
static long long (*call)(void);
static int again;

static void *works(void *unused) {
    call();
    sem_post(&called);
    while (sem_wait(&over)) {}
    if (again && call() != 42) puts("wrong");
    return unused;
}

void last_starts(long long (*what)(void), int more) {
    call = what;
    again = more;
    sem_init(&called, 0, 0);
    sem_init(&over, 0, 0);
    pthread_create(&thread, 0, works, 0);
    while (sem_wait(&called)) {}
}

static void __attribute__((destructor)) ends(void) {
    if (!call) return;
    sem_post(&over);
    pthread_join(thread, 0);
    puts("ended");
}
"#;

/// The end of a process is no unload: the threads of the host that called a library which
/// ended may still end, or call it again, after its destructors have run.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn a_library_keeps_its_memory_as_the_process_ends() {
    let dir = project("left", &RETURNS.replace("returns_", "left_"));
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), LEFT_HOST).unwrap();
    std::fs::write(dir.join("last.c"), LAST).unwrap();
    let last: &[&str] = &["-shared", "-fPIC", "last.c", "-o", "out/liblast.so", "-lpthread"];
    let host: &[&str] = &["host.c", "-o", "host", "-Lout", "-lleft", "-llast", "-lpthread", "-Wl,-rpath,$ORIGIN/out"];
    for arguments in [last, host] {
        let compiled = common::command("cc").args(arguments).current_dir(&dir).output().unwrap();
        assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    }
    for (what, says) in [(None, "done\n"), (Some("ends"), "done\nended\n"), (Some("calls"), "done\nended\n")] {
        for _ in 0..10 {
            let run = common::command(dir.join("host")).args(what).output().unwrap();
            assert!(run.status.success(), "{what:?}: {:?}", run.status);
            assert_eq!(String::from_utf8_lossy(&run.stdout), says, "{what:?}");
        }
    }
}

/// A host whose thread is stopped inside a destructor that the library left it, by a call of
/// C's that the destructor makes, while the library ends and is unloaded.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const ENDING_HOST: &str = r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <semaphore.h>
#include <signal.h>
#include <stdio.h>
#include <time.h>

static int (*locks)(pthread_mutex_t *);
static int (*stack)(const stack_t *, stack_t *);
static long long (*twice)(long long);
static sem_t called, over, held, gone;
/* Where a thread that ends is held, once: 1 in what the runtime left it, 2 in mimalloc's. */
static __thread int holds;

/* Until the library is gone. Time is what is under test: an unload that waits for the thread
   does so for as long as it is held, and has to go on after. */
static void hold(int where) {
    if (holds != where) return;
    holds = 0;
    struct timespec until;
    clock_gettime(CLOCK_REALTIME, &until);
    until.tv_sec++;
    sem_post(&held);
    while (sem_timedwait(&gone, &until) && errno == EINTR) {}
}

/* In the place of C's, which each destructor calls. */
int sigaltstack(const stack_t *new, stack_t *old) {
    hold(1);
    return stack(new, old);
}

int pthread_mutex_lock(pthread_mutex_t *mutex) {
    hold(2);
    return locks(mutex);
}

static void *works(void *where) {
    twice(21);
    sem_post(&called);
    while (sem_wait(&over)) {}
    holds = (long)where;
    return where;
}

int main(int count, char **arguments) {
    locks = (int (*)(pthread_mutex_t *))dlsym(RTLD_NEXT, "pthread_mutex_lock");
    stack = (int (*)(const stack_t *, stack_t *))dlsym(RTLD_NEXT, "sigaltstack");
    sem_init(&called, 0, 0), sem_init(&over, 0, 0), sem_init(&held, 0, 0), sem_init(&gone, 0, 0);
    long where = arguments[2][0] == 'r' ? 1 : 2;
    void *library = dlopen(arguments[1], RTLD_NOW | RTLD_LOCAL);
    twice = (long long (*)(long long))dlsym(library, "ending_twice");
    void (*stop)(void) = (void (*)(void))dlsym(library, "ending_stop");
    pthread_t thread;
    pthread_create(&thread, 0, works, (void *)where);
    while (sem_wait(&called)) {}
    if (where == 2) stop();
    sem_post(&over);
    while (sem_wait(&held)) {}
    if (where == 1) stop();
    dlclose(library);
    sem_post(&gone);
    pthread_join(thread, 0);
    puts("ended");
    return count - 3;
}
"#;

/// A thread of the host that called a library ends as the library is unloaded, after its last
/// call: the end waits for one in the destructor of the runtime's key, and the unload for one
/// in that of mimalloc's.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn a_thread_of_the_host_ends_as_the_library_is_unloaded() {
    let dir = project("ending", &RETURNS.replace("returns_", "ending_"));
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), ENDING_HOST).unwrap();
    let compiled = common::command("cc")
        .args(["-rdynamic", "host.c", "-o", "host", "-lpthread"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    for whose in ["runtime", "mimalloc"] {
        let run = common::command(dir.join("host")).arg(dir.join("out/libending.so")).arg(whose).output().unwrap();
        assert!(run.status.success(), "{whose}: {:?}: {}", run.status, String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "ended\n", "{whose}");
    }
}

const ENDS_HOST: &str = r#"import std.console
import std.env
import std.ffi

/// Whether the system has the library loaded.
fn loaded(path: String, noLoad: Int32): Bool ! ffi.LibraryError {
    let program = ffi.Library.program()
    let open = unsafe { program.function[extern fn(ffi.CString, ffi.CInt): Pointer[UInt8]]("dlopen")? }
    let handle = unsafe { open(path, 2i32 + noLoad) }
    unsafe { handle.address() } != 0
}

fn round(path: String): Int64 ! ffi.LibraryError {
    let ends = ffi.Library.open(path)?
    let start = unsafe { ends.function[extern fn(): Int64]("ends_start")? }
    unsafe { start() }
}

fn main(): !ffi.LibraryError {
    let (path, noLoad) = (env.args()[0], if env.args()[1] == "16" { 16i32 } else { 4i32 })
    // The program's output and the library's are two runtimes' own: each
    // line goes out before the library runs again.
    console.println("listening {round(path)? > 0}, loaded {loaded(path, noLoad)?}")
    _ = console.flush()
    console.println("listening {round(path)? > 0}, loaded {loaded(path, noLoad)?}")
    _ = console.flush()
    let ends = ffi.Library.open(path)?
    let twice = unsafe { ends.function[extern fn(Int64): Int64]("ends_twice")? }
    console.println("{unsafe { twice(5) }}")
    unsafe { ends.close()? }
    console.println("closed, loaded {loaded(path, noLoad)?}")
}
"#;

/// A library whose task, as the library ends, waits in its `defer` for a file.
const LINGERS: &str = r#"import std.fs
import std.time

pub extern fn lingers_start(): Int64 {
    spawn detached sleeping()
    1
}

fn sleeping() {
    defer {
        _ =
            within time.minutes(5) {
                for not fs.exists("go") {
                    time.sleep(time.milliseconds(1))
                }
                _ = fs.writeText("ended", "")
            }
    }
    time.sleep(time.hours(1))
}
"#;

/// Holds that library in a dead cycle only.
const LINGERS_HOST: &str = r#"import std.console
import std.diagnostics
import std.env
import std.ffi
import std.fs
import std.sync
import std.time

type Node = {
    next: sync.Mutex[Ref[Node]?]
    held: Array[ffi.Library]
}

/// A cycle that alone holds `held`.
fn ring(held: Array[ffi.Library]): WeakRef[Node] {
    let node = Ref(Node { next: sync.Mutex(none), held: held })
    node.value.next.set(node)
    WeakRef(node)
}

fn collections(): Int {
    diagnostics.metrics().find(each => each.name == "collector.collections").map(each => each.value) ?? 0
}

fn garbage() {
    for _ in 0..500 {
        _ = ring([])
    }
    time.sleep(time.nanoseconds(1))
}

/// Makes garbage until a collection has let go of what `kept` held: a
/// `WeakRef` gives none from when one finds the cycle, before it does, so
/// another has to end.
fn collected(kept: WeakRef[Node]) {
    for kept.get().isSome() {
        garbage()
    }
    let ended = collections()
    for collections() == ended {
        garbage()
    }
}

fn started(path: String): WeakRef[Node] ! ffi.LibraryError {
    let library = ffi.Library.open(path)?
    let start = unsafe { library.function[extern fn(): Int64]("lingers_start")? }
    _ = unsafe { start() }
    ring([library])
}

fn main(): !ffi.LibraryError {
    collected(started(env.args()[0])?)
    let other = ring([])
    collected(other)
    console.println("collected as the library ends: {not fs.exists("ended")}")
    _ = fs.writeText("go", "")
    for not fs.exists("ended") {
        time.sleep(time.milliseconds(1))
    }
    console.println("it ended")
}
"#;

/// The end of a library that Tondo built waits for its tasks, and no
/// collection waits for it: one that finds a library in a dead cycle has
/// another thread end it, and other cycles are collected meanwhile.
#[test]
fn a_library_in_a_dead_cycle_ends_apart_from_the_collection() {
    let dir = project("lingers", LINGERS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/liblingers.dylib" } else { "out/liblingers.so" });
    let host = project("lingersHost", "");
    std::fs::remove_file(host.join("src/lingersHost.to")).unwrap();
    std::fs::write(host.join("src/main.to"), LINGERS_HOST).unwrap();
    let built = tondo(&host, &["build", "--output", "host"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    // In a given order too, where the thread that ends the library runs its
    // tasks, as none else does.
    for order in [None, Some("0")] {
        for file in ["go", "ended"] {
            let _ = std::fs::remove_file(host.join(file));
        }
        let mut run = common::command(host.join("host"));
        run.arg(&shared).current_dir(&host).envs(order.map(|seed| ("TONDO_RT_SCHEDULE", seed)));
        let run = run.output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert_eq!(stdout, "collected as the library ends: true\nit ended\n", "{order:?}: {stderr}");
    }
}

/// Its task's cleanup talks to itself over the network.
const TALKS: &str = r#"import std.fs
import std.net
import std.time

pub extern fn talks_start(): Int64 {
    spawn detached waiting()
    1
}

fn answers(listener: net.Listener): !net.NetError {
    let connection = listener.accept()?
    _ = connection.reader().readLine()
    _ = connection.writer().writeLine("back")
    _ = connection.writer().flush()
}

fn talk(): String? ! net.NetError {
    let listener = net.listen("127.0.0.1", port: 0)?
    let job = spawn answers(listener)
    let connection = net.connect("127.0.0.1", port: listener.address().port)?
    _ = connection.writer().writeLine("hello")
    _ = connection.writer().flush()
    let line = connection.reader().readLine() ?? none
    job.wait()?
    line
}

fn waiting() {
    defer {
        _ =
            within time.minutes(5) {
                _ = fs.writeText("talked", (talk() ?? none) ?? "nothing")
            }
    }
    time.sleep(time.hours(1))
}
"#;

const TALKS_HOST: &str = r#"import std.console
import std.env
import std.ffi
import std.fs

fn started(path: String): !ffi.LibraryError {
    let library = ffi.Library.open(path)?
    let start = unsafe { library.function[extern fn(): Int64]("talks_start")? }
    _ = unsafe { start() }
}

fn main(): !ffi.LibraryError {
    started(env.args()[0])?
    console.println("ended: {fs.readText("talked") ?? "no"}")
}
"#;

/// The thread that ends a library in a given order runs its tasks, and waits
/// for the network and the clock as a worker does while none is ready.
#[test]
fn a_library_ends_a_cleanup_on_the_network_in_a_given_order() {
    let dir = project("talks", TALKS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libtalks.dylib" } else { "out/libtalks.so" });
    let host = project("talksHost", "");
    std::fs::remove_file(host.join("src/talksHost.to")).unwrap();
    std::fs::write(host.join("src/main.to"), TALKS_HOST).unwrap();
    let built = tondo(&host, &["build", "--output", "host"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    for order in [None, Some("0"), Some("5")] {
        let _ = std::fs::remove_file(host.join("talked"));
        let mut run = common::command(host.join("host"));
        run.arg(&shared).current_dir(&host).envs(order.map(|seed| ("TONDO_RT_SCHEDULE", seed)));
        let child = run.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let run = common::ended(child, "the library's end");
        let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert_eq!(stdout, "ended: back\n", "{order:?}: {stderr}");
    }
}

const BODIES: &str = r#"import std.http

fn fetch(sent: Sender[http.Response]) {
    var app = http.App()
    app.get("/line", _ => http.Reply.text("a line\n"))
    match app.start() {
        ok(server) => {
            match http.Client(baseUrl: server.url()).get("/line") {
                ok(response) => sent.send(response)
                err(_) => {}
            }
        }
        err(_) => {}
    }
    sent.close()
}

/// Takes a response that a task got, and with `read` 1 reads its body, with
/// 2 makes it and lets it go unread: on the thread of the caller, as it
/// takes the response without waiting.
pub extern fn bodies_read(read: Int64): Int64 {
    let (sent, got) = channel[http.Response](1)
    spawn detached fetch(sent)
    for {
        if got.isClosed() {
            break
        }
    }
    match got.receive() {
        some(response) => {
            if read == 0 {
                return 0
            }
            if read == 2 {
                _ = response.body()
                return 0
            }
            match response.body().readLine() {
                ok(some(line)) => line.length()
                _ => -1
            }
        }
        none => -2
    }
}
"#;

const BODIES_HOST: &str = r#"#include <dlfcn.h>
#include <stdio.h>

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    for (int read = 0; read < 3; read++) {
        void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
        long long (*bodies)(long long) = (long long (*)(long long))dlsym(library, "bodies_read");
        void (*stop)(void) = (void (*)(void))dlsym(library, "bodies_stop");
        printf("read %d: %lld\n", read, bodies(read));
        stop();
        dlclose(library);
        printf("%s\n", dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD) ? "loaded" : "unloaded");
    }
    return 0;
}
"#;

/// A body of HTTP read on the thread of the C host that called, as a call
/// that takes a response without waiting reads it there, is read off that
/// thread, as the runtime's futures are polled: what that keeps on the
/// thread, of tokio and of the runtime, would keep the library loaded
/// while the thread lives. So is one let go there unread.
#[test]
fn a_body_read_from_a_thread_of_the_host_lets_the_library_unload() {
    let dir = project("bodies", BODIES);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), BODIES_HOST).unwrap();
    let compiled = common::command("cc").args(["host.c", "-o", "host"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libbodies.dylib" } else { "out/libbodies.so" });
    // A worker besides the thread of the host, which spins without waiting
    // until the task it started sends: with one alone, as on a machine of
    // one processor, the library starts no worker and that task never runs.
    let run = common::command(dir.join("host")).arg(&shared).env("TONDO_WORKERS", "2").output().unwrap();
    // As in `a_library_that_tondo_built_ends_and_unloads`.
    let kept = cfg!(any(target_os = "macos", target_env = "musl"));
    let unloaded = if kept { "loaded" } else { "unloaded" };
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("read 0: 0\n{unloaded}\nread 1: 6\n{unloaded}\nread 2: 0\n{unloaded}\n"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
}

/// The library of `the_end_of_a_library_ends_the_host_futures_it_left`,
/// with its certificate and key in place of `@@CERT@@` and `@@KEY@@`, which
/// neither base64 nor the armour of PEM can hold.
const LIVES: &str = r#"import std.gzip
import std.http
import std.io
import std.net
import std.sync
import std.time

fn double(n: Int64): Int64 {
    n * 2
}

/// Twice a number, from a task of its own, which a worker runs.
pub extern fn lives_twice(n: Int64): Int64 {
    let task = spawn double(n)
    task.wait()
}

type Node = {
    next: sync.Mutex[Ref[Node]?]
    held: Array[io.Writer]
}

/// A cycle that alone holds `held`.
fn ring(held: Array[io.Writer]): WeakRef[Node] {
    let node = Ref(Node { next: sync.Mutex(none), held: held })
    node.value.next.set(node)
    WeakRef(node)
}

/// Lets go of a writer of gzip over `to` from a collection, on no task: its
/// close writes the end of the format, on a thread that the pool counts.
fn letsGo(to: io.Writer) {
    let kept = ring([gzip.writer(to)])
    for kept.get().isSome() {
        for _ in 0..500 {
            _ = ring([])
        }
        time.sleep(time.nanoseconds(1))
    }
}

/// Serves two requests that let go of such a writer: `/plain` over a
/// connection to `source`, with more to send than a socket takes, and `/tls`
/// over a connection of TLS that a listener of its own takes. Its port and
/// that listener's, as port * 65536 + listener's, or 0.
pub extern fn lives_serve(source: Int64): Int64 {
    let tls = net.Tls.pem("@@CERT@@", "@@KEY@@")
    let listener = match net.listen("127.0.0.1", 0, tls: tls) {
        ok(listener) => listener
        err(_) => return 0
    }
    var app = http.App()
    app.get("/plain", (_) {
        match net.connect("127.0.0.1", source) {
            ok(stream) => {
                // The connection keeps what the socket does not take.
                _ = stream.writer().write("a few words, ".repeat(1_000_000))
                letsGo(stream.writer())
                http.Reply.text("let go")
            }
            err(_) => http.Reply.text("no source", status: 502)
        }
    })
    // Its client sends nothing: the close waits for a handshake that goes
    // on by itself, at the workers' turns.
    app.get("/tls", (_) {
        match listener.accept() {
            ok(connection) => {
                letsGo(connection.writer())
                http.Reply.text("let go")
            }
            err(_) => http.Reply.text("no connection", status: 502)
        }
    })
    match app.start() {
        ok(server) => {
            let port = server.address().splitOnce(":").map(parts => Int.parse(parts.1) ?? 0) ?? 0
            port * 65536 + listener.address().port
        }
        err(_) => 0
    }
}
"#;

const LIVES_HOST: &str = r#"#include <arpa/inet.h>
#include <dlfcn.h>
#include <netinet/in.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

static struct sockaddr_in at(int port) {
    struct sockaddr_in to = {0};
    to.sin_family = AF_INET;
    to.sin_port = htons(port);
    to.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    return to;
}

/* A socket listening on a free port, and the port. */
static int listening(int *port) {
    struct sockaddr_in here = at(0);
    socklen_t size = sizeof here;
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    bind(fd, (struct sockaddr *)&here, sizeof here);
    listen(fd, 4);
    getsockname(fd, (struct sockaddr *)&here, &size);
    *port = ntohs(here.sin_port);
    return fd;
}

static int connected(int port) {
    struct sockaddr_in to = at(port);
    int fd = socket(AF_INET, SOCK_STREAM, 0);
    connect(fd, (struct sockaddr *)&to, sizeof to);
    return fd;
}

/* The port of a socket's own end, or of its peer's, or -1. */
static int port_of(int fd, int peer) {
    struct sockaddr_in end;
    socklen_t size = sizeof end;
    int named = peer ? getpeername(fd, (struct sockaddr *)&end, &size) : getsockname(fd, (struct sockaddr *)&end, &size);
    return named == 0 && end.sin_family == AF_INET ? ntohs(end.sin_port) : -1;
}

/* Whether this process holds a socket from `local` to `peer`: the
   library's end of a connection, which only it holds. */
static int holds(int local, int peer) {
    for (int fd = 3; fd < 1024; fd++) {
        if (port_of(fd, 0) == local && port_of(fd, 1) == peer) {
            return 1;
        }
    }
    return 0;
}

/* Asks for `path` and reads the head of the reply. */
static void ask(int client, const char *path, char *head, size_t room) {
    char request[128];
    snprintf(request, sizeof request, "GET %s HTTP/1.1\r\nHost: here\r\n\r\n", path);
    write(client, request, strlen(request));
    size_t got = 0;
    head[0] = 0;
    while (got < room - 1 && !strstr(head, "\r\n\r\n")) {
        ssize_t n = read(client, head + got, room - 1 - got);
        if (n <= 0) break;
        got += n;
        head[got] = 0;
    }
}

static int source = -1, source_port, source_peer, tls_port, tls_client_port, ended = 0;
static long received = 0;

/* Reads what the plain connection sends once the end has let the TLS
   connection go and waits for the pool, which counts the close that writes
   there, as the runtime notes in the directory of `TONDO_RT_STALLS_NOTE`:
   an end that did not wait would let the workers go before, and the close,
   whose wake is theirs, would wait for good. Marked before: the close the
   end waits for ends only as this reads, so an end that waits for it always
   sees the mark; one that did not returns as it notes, before this thread,
   which looks each millisecond, gets to the mark. */
static void *ending(void *unused) {
    char draining[4096];
    snprintf(draining, sizeof draining, "%s/draining-first", getenv("TONDO_RT_STALLS_NOTE"));
    /* By the clock, and before the watcher of the stop gives up, which
       could not say why. */
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    time_t last = now.tv_sec + 30;
    while (holds(tls_port, tls_client_port) || access(draining, F_OK) != 0) {
        clock_gettime(CLOCK_MONOTONIC, &now);
        if (now.tv_sec >= last) {
            fprintf(stderr, "the end did not %s within 30 s\n",
                    holds(tls_port, tls_client_port) ? "let the TLS connection go" : "wait for the pool");
            _exit(5);
        }
        usleep(1000);
    }
    __atomic_store_n(&ended, 1, __ATOMIC_SEQ_CST);
    static char sent[65536];
    ssize_t n;
    while ((n = read(source, sent, sizeof sent)) > 0) received += n;
    return NULL;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*serve)(long long) = (long long (*)(long long))dlsym(library, "lives_serve");
    long long (*twice)(long long) = (long long (*)(long long))dlsym(library, "lives_twice");
    void (*stop)(void) = (void (*)(void))dlsym(library, "lives_stop");
    int sources = listening(&source_port);
    long long ports = serve(source_port);
    int http_port = (int)(ports >> 16);
    tls_port = (int)(ports & 0xffff);
    char head[512];
    int tls_client = connected(tls_port);
    tls_client_port = port_of(tls_client, 0);
    ask(connected(http_port), "/tls", head, sizeof head);
    printf("tls answered %.12s\n", head);
    ask(connected(http_port), "/plain", head, sizeof head);
    printf("plain answered %.12s\n", head);
    source = accept(sources, NULL, NULL);
    source_peer = port_of(source, 1);
    printf("held: %s\n", holds(tls_port, tls_client_port) && holds(source_peer, source_port) ? "yes" : "no");
    pthread_t thread;
    pthread_create(&thread, NULL, ending, NULL);
    stop_watched(stop);
    printf("stopped after the reads: %s\n", __atomic_load_n(&ended, __ATOMIC_SEQ_CST) ? "yes" : "no");
    char drained[4096];
    snprintf(drained, sizeof drained, "%s/drained-first", getenv("TONDO_RT_STALLS_NOTE"));
    printf("drained to nothing: %s\n", access(drained, F_OK) == 0 ? "yes" : "no");
    pthread_join(thread, NULL);
    printf("sent whole: %s\n", received > 13000000 ? "yes" : "no");
    printf("let go by the stop: %s\n", !holds(tls_port, tls_client_port) && !holds(source_peer, source_port) ? "yes" : "no");
    printf("again %lld\n", twice(2));
    stop_watched(stop);
    return 0;
}
"#;

/// A library's end ends the futures of the host that its runtime left and
/// waits for the pool's jobs, while their runtime and the workers' poll
/// still run. Two closes that the pool counts, of writers of gzip that a
/// collection let go, wait when the stop begins: one for a TLS handshake
/// that its client never makes, which the end of its future fails, as
/// nothing else would; the other on a socket, which the host reads once the
/// first went and the end waits for the pool, and whose wake comes from the
/// workers' poll, so that the end, which waits for it, must not have let
/// them go; it returns with nothing left in the pool, which its first drain
/// notes (`draining-first`, `drained-first`), so that one that returned
/// while the close still waited fails whatever the order of the threads, as
/// does an end whose first drain did not wait for it.
/// The library's end of both connections is closed once the stop returns,
/// and the library's next life runs a task.
#[test]
fn the_end_of_a_library_ends_the_host_futures_it_left() {
    use rcgen::{CertificateParams, KeyPair};
    let key = KeyPair::generate().unwrap();
    let certificate = CertificateParams::new(vec!["localhost".to_string()]).unwrap().self_signed(&key).unwrap();
    let escaped = |pem: String| pem.replace('\n', "\\n");
    let source =
        LIVES.replace("@@CERT@@", &escaped(certificate.pem())).replace("@@KEY@@", &escaped(key.serialize_pem()));
    let dir = project("lives", &source);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), format!("{WATCHED_STOP}{LIVES_HOST}")).unwrap();
    let compiled =
        common::command("cc").args(["host.c", "-o", "host", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/liblives.dylib" } else { "out/liblives.so" });
    let notes = dir.join("notes");
    let _ = std::fs::remove_dir_all(&notes);
    std::fs::create_dir_all(&notes).unwrap();
    let child = common::command(dir.join("host"))
        .arg(&shared)
        .env("TONDO_RT_STALLS_NOTE", &notes)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let run = common::ended(child, "a host whose library's end waits for the pool");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "tls answered HTTP/1.1 200\nplain answered HTTP/1.1 200\nheld: yes\nstopped after the reads: yes\n\
         drained to nothing: yes\nsent whole: yes\nlet go by the stop: yes\nagain 4\n",
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
}

/// What the hosts of a library's end share: a stop that never returns ends
/// the host, saying so, after a minute.
const WATCHED_STOP: &str = r#"#include <pthread.h>
#include <stdio.h>
#include <unistd.h>

static int stops_done;

static void *watch(void *expected) {
    sleep(60);
    if (__atomic_load_n(&stops_done, __ATOMIC_SEQ_CST) < (long)expected) {
        fprintf(stderr, "the stop did not return within 60 s\n");
        _exit(3);
    }
    return NULL;
}

static void stop_watched(void (*stop)(void)) {
    pthread_t thread;
    pthread_create(&thread, NULL, watch, (void *)(long)(stops_done + 1));
    pthread_detach(thread);
    stop();
    __atomic_add_fetch(&stops_done, 1, __ATOMIC_SEQ_CST);
}
"#;

/// The library of `a_library_whose_process_feeds_from_a_silent_socket_ends`.
const FEEDS: &str = r#"import std.net
import std.process

/// Starts `cat` with its input from a connection to `port` that sends
/// nothing and its output nowhere, and lets it go on: a thread of the
/// runtime feeds it, which waits in the runtime of HTTP for the
/// connection's bytes. 1 once started, or 0.
pub extern fn feeds_start(port: Int64): Int64 {
    let stream = match net.connect("127.0.0.1", port) {
        ok(stream) => stream
        err(_) => return 0
    }
    match process.command("cat").stdin(process.Input.Reader(stream.reader())).stdout(process.Output.Null).start() {
        ok(child) => {
            child.detach()
            1
        }
        err(_) => 0
    }
}
"#;

const FEEDER: &str = r#"#include <arpa/inet.h>
#include <dlfcn.h>
#include <netinet/in.h>
#include <sys/socket.h>

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct sockaddr_in here = {0};
    here.sin_family = AF_INET;
    here.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    socklen_t size = sizeof here;
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    bind(listener, (struct sockaddr *)&here, sizeof here);
    listen(listener, 1);
    getsockname(listener, (struct sockaddr *)&here, &size);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*start)(long long) = (long long (*)(long long))dlsym(library, "feeds_start");
    void (*stop)(void) = (void (*)(void))dlsym(library, "feeds_stop");
    printf("started: %lld\n", start(ntohs(here.sin_port)));
    int source = accept(listener, NULL, NULL);
    /* The feeder waits in the runtime when the stop begins; later, the
       stop would refuse it the runtime, which ends it too. */
    usleep(200000);
    stop_watched(stop);
    printf("stopped\n");
    dlclose(library);
    printf("%s\n", dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD) ? "loaded" : "unloaded");
    close(source);
    return 0;
}
"#;

/// A library whose process takes its input from a connection that sends
/// nothing ends, and unloads: the thread that feeds the process waits in
/// the runtime of HTTP for the connection's bytes, which no worker's poll
/// is left to wake once the workers have gone, and the end closes the
/// runtime to it, which ends that wait, before it frees the runtime and
/// joins its threads.
#[test]
fn a_library_whose_process_feeds_from_a_silent_socket_ends() {
    let dir = project("feeds", FEEDS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), format!("{WATCHED_STOP}{FEEDER}")).unwrap();
    let compiled =
        common::command("cc").args(["host.c", "-o", "host", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libfeeds.dylib" } else { "out/libfeeds.so" });
    let child =
        common::command(dir.join("host")).arg(&shared).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let run = common::ended(child, "a host whose library feeds a process from a silent socket");
    // As in `a_library_that_tondo_built_ends_and_unloads`.
    let kept = cfg!(any(target_os = "macos", target_env = "musl"));
    let unloaded = if kept { "loaded" } else { "unloaded" };
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("started: 1\nstopped\n{unloaded}\n"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
}

/// The library of `a_library_ends_a_task_whose_short_work_waits_behind_64_replies`.
const CROWDED: &str = r#"import std.fs
import std.http
import std.net
import std.zstd

/// Serves replies read through zstd, which reads nothing as it is made: `/`
/// from a connection to `source` that sends nothing, which waits without a
/// thread, and `/file/<n>` from the FIFO `<n>.fifo`, one of `fifos` that nobody
/// writes, on a thread of the I/O pool, as long work. All are open before the
/// first is read, as an open is short work and could leave one more thread of
/// the pool than there are reads. Its port, or 0.
pub extern fn crowded_serve(source: Int64, fifos: Int64): Int64 {
    var app = http.App()
    for n in 0..fifos {
        match fs.open("{n}.fifo", fs.OpenMode.Read) {
            ok(file) => {
                let body = zstd.reader(file.reader())
                app.get("/file/{n}", _ => http.Reply.stream(body))
            }
            err(_) => return 0
        }
    }
    app.get("/", (_) {
        match net.connect("127.0.0.1", source) {
            ok(stream) => http.Reply.stream(zstd.reader(stream.reader()))
            err(_) => http.Reply.text("no source", status: 502)
        }
    })
    match app.start() {
        ok(server) => server.address().splitOnce(":").map(parts => Int.parse(parts.1) ?? 0) ?? 0
        err(_) => 0
    }
}

/// Starts a task that asks whether `/` exists, short work of the pool. 1.
pub extern fn crowded_ask(): Int64 {
    spawn detached exists()
    1
}

fn exists() {
    _ = fs.exists("/")
}
"#;

const CROWDED_HOST: &str = r#"#include <arpa/inet.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/stat.h>

static struct sockaddr_in at(int port) {
    struct sockaddr_in to = {0};
    to.sin_family = AF_INET;
    to.sin_port = htons(port);
    to.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    return to;
}

static int fifos[64];

/* Ends the FIFOs once the end waits for the pool, where the replies' reads
   wait: then only an end that never gets to the pool waits for good. */
static void *ending(void *unused) {
    char draining[4096];
    snprintf(draining, sizeof draining, "%s/draining-first", getenv("TONDO_RT_STALLS_NOTE"));
    while (access(draining, F_OK) != 0) {
        usleep(1000);
    }
    for (int i = 0; i < 64; i++) {
        close(fifos[i]);
    }
    return NULL;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct sockaddr_in here = at(0);
    socklen_t size = sizeof here;
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    bind(listener, (struct sockaddr *)&here, sizeof here);
    listen(listener, 128);
    getsockname(listener, (struct sockaddr *)&here, &size);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*serve)(long long, long long) = (long long (*)(long long, long long))dlsym(library, "crowded_serve");
    long long (*ask)(void) = (long long (*)(void))dlsym(library, "crowded_ask");
    void (*stop)(void) = (void (*)(void))dlsym(library, "crowded_stop");
    /* As many replies as the pool has threads for short work, each with its
       head read: those over the FIFOs, asked for with an argument, wait on a
       thread of the pool each. */
    int from_file = argc > 2, served = 0;
    /* Four files for each reply over a FIFO, past the 256 that macOS gives. */
    struct rlimit files;
    getrlimit(RLIMIT_NOFILE, &files);
    if (files.rlim_cur < 1024) files.rlim_cur = 1024;
    setrlimit(RLIMIT_NOFILE, &files);
    for (int i = 0; from_file && i < 64; i++) {
        char fifo[32];
        snprintf(fifo, sizeof fifo, "%d.fifo", i);
        unlink(fifo);
        mkfifo(fifo, 0600);
        fifos[i] = open(fifo, O_RDWR);
    }
    struct sockaddr_in server = at((int)serve(ntohs(here.sin_port), from_file ? 64 : 0));
    for (int i = 0; i < 64; i++) {
        char path[32] = "";
        if (from_file) snprintf(path, sizeof path, "file/%d", i);
        char request[128];
        snprintf(request, sizeof request, "GET /%s HTTP/1.1\r\nHost: here\r\n\r\n", path);
        int client = socket(AF_INET, SOCK_STREAM, 0);
        connect(client, (struct sockaddr *)&server, sizeof server);
        write(client, request, strlen(request));
        char head[512];
        size_t got = 0;
        head[0] = 0;
        while (got < sizeof head - 1 && !strstr(head, "\r\n\r\n")) {
            ssize_t n = read(client, head + got, sizeof head - 1 - got);
            if (n <= 0) break;
            got += n;
            head[got] = 0;
        }
        served += strncmp(head, "HTTP/1.1 200", 12) == 0;
        if (!from_file) accept(listener, NULL, NULL);
    }
    printf("served: %d\n", served);
    usleep(200000);
    /* The task's question waits in the pool's queue, behind the reads. */
    printf("asked: %lld\n", ask());
    usleep(200000);
    if (from_file) {
        pthread_t thread;
        pthread_create(&thread, NULL, ending, NULL);
        pthread_detach(thread);
    }
    stop_watched(stop);
    printf("stopped\n");
    dlclose(library);
    printf("%s\n", dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD) ? "loaded" : "unloaded");
    return 0;
}
"#;

/// A library that serves 64 replies read through zstd from FIFOs that nobody
/// writes ends a task that has short work of the I/O pool, and unloads. Counted
/// among the 64 threads of short work, the replies' reads kept the task's
/// `fs.exists` in the queue, and the end waited for the task, whose cancel does
/// not end short work, before it got to the pool, whose wait the host answers
/// by ending the FIFOs. Each reply has its own: as the last writer of one
/// closes, macOS wakes one of the reads that wait on it and leaves the others.
#[test]
fn a_library_ends_a_task_whose_short_work_waits_behind_64_replies() {
    crowded("crowded", &["file"]);
}

/// So does one whose replies are read from connections that send nothing, which
/// its host never ends: a read through zstd of a connection waits as the
/// connection's does, without a thread, and goes with the reply. On a thread of
/// the pool, it held the end for good.
#[test]
fn a_library_ends_with_replies_whose_sources_never_do() {
    crowded("silent", &[]);
}

fn crowded(name: &str, arguments: &[&str]) {
    let dir = project(name, CROWDED);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(
        dir.join("host.c"),
        format!("{WATCHED_STOP}{CROWDED_HOST}").replace("crowded_stop", &format!("{name}_stop")),
    )
    .unwrap();
    let compiled =
        common::command("cc").args(["host.c", "-o", "host", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let extension = if cfg!(target_os = "macos") { "dylib" } else { "so" };
    let notes = dir.join("notes");
    let _ = std::fs::remove_dir_all(&notes);
    std::fs::create_dir_all(&notes).unwrap();
    let child = common::command(dir.join("host"))
        .arg(dir.join(format!("out/lib{name}.{extension}")))
        .args(arguments)
        .current_dir(&dir)
        .env("TONDO_RT_STALLS_NOTE", &notes)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let run = common::ended(child, "a host whose library serves 64 replies that wait");
    // As in `a_library_that_tondo_built_ends_and_unloads`.
    let kept = cfg!(any(target_os = "macos", target_env = "musl"));
    let unloaded = if kept { "loaded" } else { "unloaded" };
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("served: 64\nasked: 1\nstopped\n{unloaded}\n"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
}

/// The library of `a_library_that_heard_signals_gives_the_host_its_handlers`.
const HEARD: &str = r#"import std.env
import std.http
import std.process
import std.time

/// Serves `/` while a task of its own waits for the signals that end a
/// server. Its port, or 0.
pub extern fn heard_serve(): Int64 {
    var app = http.App()
    app.get("/", _ => http.Reply.text("here"))
    match app.start() {
        ok(server) => {
            let port = server.address().splitOnce(":").map(parts => Int.parse(parts.1) ?? 0) ?? 0
            spawn detached server.wait()
            port
        }
        err(_) => 0
    }
}

/// Sends the process `User1` and takes it from a channel of its own: 1 once
/// it came, within 5 s, or 0.
pub extern fn heard_signal(): Int64 {
    let heard = process.signals(process.Signal.User1)
    if process.signal(env.processId(), process.Signal.User1).isErr() {
        return 0
    }
    let came = within time.seconds(5) { heard.receive() }
    if came.isErr() { 0 } else { 1 }
}
"#;

const HEARER: &str = r#"#include <arpa/inet.h>
#include <dlfcn.h>
#include <netinet/in.h>
#include <signal.h>
#include <string.h>
#include <sys/socket.h>

static int heard;

static void mine(int signal) {
    (void)signal;
    __atomic_add_fetch(&heard, 1, __ATOMIC_SEQ_CST);
}

static const int ASKED[] = {SIGINT, SIGTERM, SIGQUIT, SIGUSR1, SIGPIPE};

/* Whether each signal the library may catch has the host's handler. */
static int all_mine(void) {
    for (int at = 0; at < 5; at++) {
        struct sigaction now;
        sigaction(ASKED[at], NULL, &now);
        if (now.sa_handler != mine) {
            return 0;
        }
    }
    return 1;
}

/* The head of the reply to a request of `/`. */
static void ask(int port, char *head, size_t room) {
    struct sockaddr_in to = {0};
    to.sin_family = AF_INET;
    to.sin_port = htons(port);
    to.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    int client = socket(AF_INET, SOCK_STREAM, 0);
    connect(client, (struct sockaddr *)&to, sizeof to);
    const char *request = "GET / HTTP/1.1\r\nHost: here\r\nConnection: close\r\n\r\n";
    write(client, request, strlen(request));
    size_t got = 0;
    head[0] = 0;
    while (got < room - 1 && !strstr(head, "\r\n\r\n")) {
        ssize_t n = read(client, head + got, room - 1 - got);
        if (n <= 0) break;
        got += n;
        head[got] = 0;
    }
    close(client);
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct sigaction handler = {0};
    handler.sa_handler = mine;
    handler.sa_flags = SA_RESTART;
    sigemptyset(&handler.sa_mask);
    for (int at = 0; at < 5; at++) {
        sigaction(ASKED[at], &handler, NULL);
    }
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*serve)(void) = (long long (*)(void))dlsym(library, "heard_serve");
    long long (*signal_itself)(void) = (long long (*)(void))dlsym(library, "heard_signal");
    void (*stop)(void) = (void (*)(void))dlsym(library, "heard_stop");
    char head[512];
    /* Two lives of the library, loaded once: the second starts again. */
    for (int life = 0; life < 2; life++) {
        ask((int)serve(), head, sizeof head);
        printf("life %d serves: %.12s\n", life, head);
        printf("life %d heard: %lld\n", life, signal_itself());
        printf("life %d caught: %s\n", life, all_mine() ? "no" : "yes");
        stop_watched(stop);
        printf("life %d handlers after: %s\n", life, all_mine() ? "the host's" : "the library's");
        raise(SIGUSR1);
        printf("life %d the host heard: %d\n", life, __atomic_load_n(&heard, __ATOMIC_SEQ_CST));
    }
    dlclose(library);
    printf("%s\n", dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD) ? "loaded" : "unloaded");
    return 0;
}
"#;

/// A library whose server waited for the signals that end it, and which
/// took a signal on a channel of its own, gives the host back its handlers
/// at its end, of those and of `SIGPIPE`, and a signal then goes to the
/// host's; it ends the thread that read them, so that it unloads; and
/// started again, loaded still, it takes a signal again and serves again.
#[test]
fn a_library_that_heard_signals_gives_the_host_its_handlers() {
    let dir = project("heard", HEARD);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), format!("{WATCHED_STOP}{HEARER}")).unwrap();
    let compiled =
        common::command("cc").args(["host.c", "-o", "host", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libheard.dylib" } else { "out/libheard.so" });
    let child =
        common::command(dir.join("host")).arg(&shared).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let run = common::ended(child, "a host whose library heard signals");
    // As in `a_library_that_tondo_built_ends_and_unloads`.
    let kept = cfg!(any(target_os = "macos", target_env = "musl"));
    let unloaded = if kept { "loaded" } else { "unloaded" };
    let life = |n: usize| {
        format!(
            "life {n} serves: HTTP/1.1 200\nlife {n} heard: 1\nlife {n} caught: yes\n\
             life {n} handlers after: the host's\nlife {n} the host heard: {}\n",
            n + 1
        )
    };
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("{}{}{unloaded}\n", life(0), life(1)),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
}

/// Counts the keys of POSIX threads that the process has left before and after lives of the
/// library of `HEARD`, each with the runtime of HTTP and the thread that hears signals. It
/// has a key of its own that holds 1 on every thread from its beginning, as a tool's may.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const KEYS_HOST: &str = r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>

static pthread_key_t mine;
static int (*creates)(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *);
struct begins { void *(*what)(void *); void *with; };

static void *marked(void *given) {
    struct begins begins = *(struct begins *)given;
    free(given);
    pthread_setspecific(mine, (void *)1);
    return begins.what(begins.with);
}

/* In the place of C's, for the library too. */
int pthread_create(pthread_t *thread, const pthread_attr_t *how, void *(*what)(void *), void *with) {
    struct begins *begins = malloc(sizeof *begins);
    *begins = (struct begins){what, with};
    int status = creates(thread, how, marked, begins);
    if (status) free(begins);
    return status;
}

static int left(void) {
    static pthread_key_t keys[2048];
    int count = 0;
    while (count < 2048 && !pthread_key_create(&keys[count], 0)) count++;
    for (int each = 0; each < count; each++) pthread_key_delete(keys[each]);
    return count;
}

int main(int count, char **arguments) {
    (void)count;
    creates = (int (*)(pthread_t *, const pthread_attr_t *, void *(*)(void *), void *))dlsym(RTLD_NEXT, "pthread_create");
    pthread_key_create(&mine, 0);
    for (int life = 0; life < 6; life++) {
        int before = left();
        void *library = dlopen(arguments[1], RTLD_NOW | RTLD_LOCAL);
        /* Of HTTP alone, of signals alone, or of both; and once more after its end. */
        for (int turn = 0; turn < 2; turn++) {
            if (life % 3 != 1) ((long long (*)(void))dlsym(library, "keys_serve"))();
            if (life % 3 != 0) ((long long (*)(void))dlsym(library, "keys_signal"))();
            ((void (*)(void))dlsym(library, "keys_stop"))();
        }
        dlclose(library);
        /* It says so of a key that somebody deleted. */
        const char *is = pthread_setspecific(mine, (void *)1) ? "deleted" : "kept";
        printf("%d gone, mine %s, ", before - left(), is);
        puts(dlopen(arguments[1], RTLD_NOW | RTLD_NOLOAD) ? "loaded" : "unloaded");
    }
    return 0;
}
"#;

/// A library leaves no key of POSIX threads behind as it is unloaded, of which a process has
/// 1024: not its runtime's, nor mimalloc's, nor the one of Rust's std; and takes none of the
/// host's.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn a_library_leaves_no_key_of_threads() {
    let dir = project("keys", &HEARD.replace("heard_", "keys_"));
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), KEYS_HOST).unwrap();
    let compiled = common::command("cc")
        .args(["-rdynamic", "host.c", "-o", "host", "-lpthread"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let run = common::command(dir.join("host")).arg(dir.join("out/libkeys.so")).output().unwrap();
    assert!(run.status.success(), "{:?}: {}", run.status, String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "0 gone, mine kept, unloaded\n".repeat(6));
}

/// The library of `a_signal_no_longer_heard_is_the_hosts`.
const HUNG: &str = r#"import std.env
import std.process
import std.time

/// Sends the process `Hangup` and takes it from a channel of its own, which it lets go of:
/// 1 once it came, or 0.
pub extern fn hung_hears(): Int64 {
    let heard = process.signals(process.Signal.Hangup)
    if process.signal(env.processId(), process.Signal.Hangup).isErr() {
        return 0
    }
    let came = within time.seconds(60) { heard.receive() }
    if came.isErr() { 0 } else { 1 }
}
"#;

const HUNG_HOST: &str = r#"#include <dlfcn.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <unistd.h>

static int said[2];
static struct sigaction under;

static void mine(int signal) {
    char is = signal;
    (void)!write(said[1], &is, 1);
}

/* Put over the library's, which it calls. */
static void over(int signal, siginfo_t *info, void *context) {
    char is = 100;
    (void)!write(said[1], &is, 1);
    under.sa_sigaction(signal, info, context);
}

/* What a handler of the host's said next, or 0 after so long. */
static int next(int milliseconds) {
    struct pollfd fd = {.fd = said[0], .events = POLLIN};
    char is = 0;
    int ready;
    /* The signal itself ends a wait. */
    while ((ready = poll(&fd, 1, milliseconds)) < 0) {}
    if (ready > 0) (void)!read(said[0], &is, 1);
    return is;
}

int main(int count, char **arguments) {
    (void)count;
    setvbuf(stdout, NULL, _IONBF, 0);
    if (pipe(said)) return 1;
    struct sigaction handler = {.sa_handler = mine, .sa_flags = SA_RESTART};
    int asked[] = {SIGHUP, SIGTERM, SIGQUIT};
    for (int at = 0; at < 3; at++) sigaction(asked[at], &handler, NULL);
    signal(SIGINT, SIG_IGN);
    void *library = dlopen(arguments[1], RTLD_NOW | RTLD_LOCAL);
    long long (*hears)(void) = (long long (*)(void))dlsym(library, "hung_hears");
    /* The library hears it again after the host did. */
    for (int turn = 0; turn < 2; turn++) {
        printf("heard %lld\n", hears());
        raise(SIGINT);
        for (int at = 0; at < 6; at++) {
            raise(asked[at / 2]);
            int is = next(60000);
            printf("%s\n", is == asked[at / 2] ? "the host's" : is ? "another" : "nobody's");
        }
    }
    printf("heard %lld\n", hears());
    struct sigaction above = {.sa_sigaction = over, .sa_flags = SA_RESTART | SA_SIGINFO};
    sigaction(SIGHUP, &above, &under);
    int overs = 0, rounds = 0, is = 0;
    /* The one over it hears each, once; the one under it all but the first or few. */
    while (is != SIGHUP) {
        raise(SIGHUP);
        rounds++;
        while ((is = next(10)) == 100) overs++;
    }
    printf("over it: %s\n", overs == rounds ? "each" : "not each");
    return 0;
}
"#;

/// A signal that the library caught, or heard on a channel it let go of, goes to the host's
/// own handler, from the first, and does not end the host; and the library hears it when it
/// asks again.
#[test]
fn a_signal_no_longer_heard_is_the_hosts() {
    let dir = project("hung", HUNG);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), HUNG_HOST).unwrap();
    let compiled = common::command("cc").args(["host.c", "-o", "host"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libhung.dylib" } else { "out/libhung.so" });
    let child =
        common::command(dir.join("host")).arg(&shared).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let run = common::ended(child, "a host with handlers of its own");
    let turn = format!("heard 1\n{}", "the host's\n".repeat(6));
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("{turn}{turn}heard 1\nover it: each\n"),
        "{:?}: {}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "{:?}", run.status);
}

/// The library of `a_library_that_let_go_of_a_connection_with_bytes_to_send_ends_it`.
const KEEPS: &str = r#"import std.net

/// Connects to `port` and writes `size` bytes, more than the connection
/// takes while the other side reads nothing, and lets the stream go with
/// the rest to send, which the connection then holds itself to send. 1
/// once written, or 0.
pub extern fn keeps_write(port: Int64, size: Int64): Int64 {
    let stream = match net.connect("127.0.0.1", port) {
        ok(stream) => stream
        err(_) => return 0
    }
    match stream.write("x".repeat(size)) {
        ok(_) => 1
        err(_) => 0
    }
}
"#;

const KEEPER: &str = r#"#include <arpa/inet.h>
#include <dlfcn.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <sys/time.h>

#define SIZE (32 << 20)

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    struct sockaddr_in here = {0};
    here.sin_family = AF_INET;
    here.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    socklen_t size = sizeof here;
    int listener = socket(AF_INET, SOCK_STREAM, 0);
    int small = 4096;
    setsockopt(listener, SOL_SOCKET, SO_RCVBUF, &small, sizeof small);
    bind(listener, (struct sockaddr *)&here, sizeof here);
    listen(listener, 1);
    getsockname(listener, (struct sockaddr *)&here, &size);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*write_rest)(long long, long long) =
        (long long (*)(long long, long long))dlsym(library, "keeps_write");
    void (*stop)(void) = (void (*)(void))dlsym(library, "keeps_stop");
    printf("written: %lld\n", write_rest(ntohs(here.sin_port), SIZE));
    int peer = accept(listener, NULL, NULL);
    stop_watched(stop);
    printf("stopped\n");
    /* Read only now: what the library held past its end would never come,
       nor the end after it, with no worker left to send it. */
    struct timeval bound = {10, 0};
    setsockopt(peer, SOL_SOCKET, SO_RCVTIMEO, &bound, sizeof bound);
    static char room[1 << 16];
    long long got = 0;
    ssize_t read_now;
    while ((read_now = read(peer, room, sizeof room)) > 0) {
        got += read_now;
    }
    if (read_now < 0) {
        fprintf(stderr, "the connection did not end within 10 s of its last byte, after %lld\n", got);
        return 4;
    }
    printf("ended %s\n", got < SIZE ? "before its rest" : "after all of it");
    dlclose(library);
    printf("%s\n", dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD) ? "loaded" : "unloaded");
    close(peer);
    return 0;
}
"#;

/// A library that let go of a connection with bytes to send, to a peer
/// that reads nothing, ends it: the connection holds itself to send them,
/// which no worker does once the workers have gone, and the end ends its
/// writing without them, as a program's exit does, rather than leave the
/// socket open for the next life's workers to go on with.
#[test]
fn a_library_that_let_go_of_a_connection_with_bytes_to_send_ends_it() {
    let dir = project("keeps", KEEPS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), format!("{WATCHED_STOP}{KEEPER}")).unwrap();
    let compiled =
        common::command("cc").args(["host.c", "-o", "host", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libkeeps.dylib" } else { "out/libkeeps.so" });
    let child =
        common::command(dir.join("host")).arg(&shared).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let run = common::ended(child, "a host whose library let go of a connection with bytes to send");
    // As in `a_library_that_tondo_built_ends_and_unloads`.
    let kept = cfg!(any(target_os = "macos", target_env = "musl"));
    let unloaded = if kept { "loaded" } else { "unloaded" };
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        format!("written: 1\nstopped\nended before its rest\n{unloaded}\n"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
}

const NAPS: &str = r#"import std.diagnostics
import std.time

/// Gives `n` back after `n` milliseconds: the call waits, and a worker
/// ends it, unless they passed before it came to wait.
pub extern fn naps_nap(n: Int64): Int64 {
    time.sleep(time.milliseconds(n))
    n
}

/// The workers idle, read under the queue's lock, under which a worker
/// that goes to sleep judges whether the program can go on: a call that
/// does not wait, which needs none.
pub extern fn naps_idle(): Int64 {
    diagnostics.metrics().find(each => each.name == "workers.idle").map(each => each.value) ?? -1
}
"#;

const NAPPER: &str = r#"#include <dlfcn.h>
#include <stdio.h>
#include <unistd.h>

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*nap)(long long) = (long long (*)(long long))dlsym(library, "naps_nap");
    long long (*idle)(void) = (long long (*)(void))dlsym(library, "naps_idle");
    void (*stop)(void) = (void (*)(void))dlsym(library, "naps_stop");
    for (int life = 0; life < 2; life++) {
        printf("life %d: %lld\n", life, nap(1));
        // The worker asleep, having judged as it went: then the end. A call
        // whose millisecond passed before it waited started none, so another
        // is made, until one waits.
        while (idle() < 1) {
            if (nap(1) != 1) return 1;
            usleep(100);
        }
        stop();
    }
    return 0;
}
"#;

/// A library's runtime starts every worker it is given, as the thread of
/// its host that calls it is none of them: with one, a call that waits
/// ends, in each life of the runtime. The workers start when a call first
/// waits, and on a busy machine a sleep of a millisecond may be over before
/// it does, as the runtime's monitor ends it: that call returns on its
/// host's thread, with no worker started, so the host calls until one is
/// there. The worker then goes to sleep, and the end of the life waits for
/// it to: as it went, it judged whether the program can go on, which in a
/// library, whose host may call it at any time, is never a deadlock
/// (`stalled`). Natively, judged as a program's, it was one whenever the
/// worker judged: the host's thread, counted as the runtime's first, left
/// no thread unknown that could call back, whether or not it still counted
/// among the threads that wait for a call. Under an emulator, whose own
/// threads count as threads of C that may call back, it is not one, and the
/// test shows the call's end alone.
#[test]
fn a_library_given_one_worker_ends_a_call_that_waits() {
    let dir = project("naps", NAPS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("napper.c"), NAPPER).unwrap();
    let compiled = common::command("cc").args(["napper.c", "-o", "napper"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libnaps.dylib" } else { "out/libnaps.so" });
    let child = common::command(dir.join("napper"))
        .arg(&shared)
        .env("TONDO_WORKERS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let run = common::ended(child, "a call that waits, in a library given one worker,");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "life 0: 1\nlife 1: 1\n",
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success());
}

const LOGGED: &str = r#"import std.console

fn half(n: Int64): Int64 {
    let halved = n / 2
    let more = halved + 1
    console.println("{halved} {more}")
    halved
}

pub extern fn logged_half(n: Int64): Int64 {
    half(n)
}
"#;

const LOGGED_HOST: &str = r#"#include <dlfcn.h>
#include <stdio.h>

int main(int argc, char **argv) {
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*half)(long long) = (long long (*)(long long))dlsym(library, "logged_half");
    void (*stop)(void) = (void (*)(void))dlsym(library, "logged_stop");
    half(4);
    fprintf(stderr, "ready\n");
    getchar();
    stop();
    fprintf(stderr, "stopped\n");
    half(6);
    stop();
    return 0;
}
"#;

/// A library ends with a tool's logpoint in it: the threads that send what
/// its hits waited for and that take it out end too, as its end waits for
/// every thread it started, and its code is back as it was for a next life.
#[test]
fn a_library_ends_with_a_logpoint_in_it() {
    // Only Linux lets a program change its code.
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = project("logged", LOGGED);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), LOGGED_HOST).unwrap();
    let compiled = common::command("cc").args(["host.c", "-o", "host"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let mut host = common::Started::new(
        common::command(dir.join("host"))
            .arg(dir.join("out/liblogged.so"))
            .env("TONDO_DIAGNOSTICS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut said = BufReader::new(host.stderr.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");
    let place = LOGGED.lines().position(|line| line.contains("let halved")).unwrap() + 1;
    let mut tool = common::Started::new(
        common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["logpoint", &host.id().to_string(), &format!("logged.to:{place}"), "--for", "3600"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut told = BufReader::new(tool.stderr.take().unwrap());
    line.clear();
    told.read_line(&mut line).unwrap();
    assert!(line.contains("a logpoint on"), "{line}");
    host.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
    let run = common::ended(host.take(), "a host whose library had a logpoint as it ended");
    line.clear();
    said.read_line(&mut line).unwrap();
    assert_eq!((line.as_str(), String::from_utf8_lossy(&run.stdout).as_ref()), ("stopped\n", "2 3\n3 4\n"));
    assert!(run.status.success(), "{:?}", run.status);
}

const LISTENER_HOST: &str = r#"#include <dlfcn.h>
#include <stdio.h>
#include <sys/socket.h>
#include <unistd.h>

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    long long (*twice)(long long) = (long long (*)(long long))dlsym(library, "listens_twice");
    void (*stop)(void) = (void (*)(void))dlsym(library, "listens_stop");
    printf("%lld\n", twice(2));
    int closes = 0;
    scanf("%d", &closes);
    getchar();
    // The number on which the library listens for the tools, which this did not open.
    int closed = 0;
    for (int fd = 3; closes && fd < 256; fd++) {
        int listens = 0;
        socklen_t size = sizeof listens;
        if (!getsockopt(fd, SOL_SOCKET, SO_ACCEPTCONN, &listens, &size) && listens) closed += !close(fd);
    }
    printf("%d closed\n", closed);
    getchar();
    stop();
    printf("stopped\n");
    return 0;
}
"#;

/// A library ends whatever became of the socket of its tools, by whose path its end wakes
/// the thread that answers them: closed by the host, and made again at once, never, or once
/// it can be; or there, with its directory gone.
#[test]
fn a_library_ends_whatever_became_of_its_tools_socket() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    if !cfg!(target_os = "linux") {
        return;
    }
    let dir = project("listens", "pub extern fn listens_twice(n: Int64): Int64 {\n    n * 2\n}\n");
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), LISTENER_HOST).unwrap();
    let compiled = common::command("cc").args(["host.c", "-o", "host", "-ldl"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    // The path of a socket may not be long.
    let sockets = std::env::temp_dir().join(format!("tondo-lost-{}", std::process::id()));
    for case in ["again", "never", "later", "gone"] {
        std::fs::create_dir_all(&sockets).unwrap();
        let mut host = common::command(dir.join("host"));
        host.arg(dir.join("out/liblistens.so")).env("TONDO_DIAGNOSTICS", "1").env("TMPDIR", &sockets);
        let mut host = common::Started::new(
            host.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap(),
        );
        let mut says = BufReader::new(host.stdout.take().unwrap()).lines().map(Result::unwrap);
        assert_eq!(says.next().as_deref(), Some("4"));
        let closes = if case == "gone" { "0" } else { "1" };
        writeln!(host.stdin.as_mut().unwrap(), "{closes}").unwrap();
        assert_eq!(says.next(), Some(format!("{closes} closed")));
        let directory = std::fs::read_dir(&sockets).unwrap().next().unwrap().unwrap().path();
        let allow = |mode| std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode)).unwrap();
        let socket = directory.join(host.id().to_string());
        let answered = || {
            let mut tool = std::os::unix::net::UnixStream::connect(&socket).ok()?;
            tool.set_read_timeout(Some(common::CAP)).unwrap();
            common::authenticate_diagnostics(&mut tool);
            tool.write_all(b"info\n").ok()?;
            (tool.read(&mut [0]).ok()? == 1).then_some(())
        };
        if case == "never" || case == "later" {
            allow(0o500);
        }
        match case {
            "gone" => std::fs::remove_dir_all(&directory).unwrap(),
            // The first tool afterwards, whose connection ends, has it listen again.
            _ => _ = answered(),
        }
        if case == "again" || case == "later" {
            allow(0o700);
            common::until("a tool answered again", answered);
        }
        host.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
        let run = common::ended(host.take(), "a host whose library lost the socket of its tools");
        if case == "never" {
            allow(0o700);
        }
        std::fs::remove_dir_all(&sockets).unwrap();
        assert_eq!(says.next().as_deref(), Some("stopped"), "{case}");
        assert!(run.status.success(), "{:?}", run.status);
    }
}

const STOPPER: &str = r#"#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <unistd.h>

static long long (*nap)(long long);
static int ended;

static void *calls(void *argument) {
    long right = 0;
    for (int i = 0; i < 100; i++) right += nap(1) == 1;
    __atomic_add_fetch(&ended, 1, __ATOMIC_SEQ_CST);
    return (void *)right;
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    nap = (long long (*)(long long))dlsym(library, "stops_nap");
    void (*stop)(void) = (void (*)(void))dlsym(library, "stops_stop");
    pthread_t threads[4];
    for (long i = 0; i < 4; i++) pthread_create(&threads[i], NULL, calls, NULL);
    long stops = 0;
    while (__atomic_load_n(&ended, __ATOMIC_SEQ_CST) < 4) {
        stop();
        stops++;
        usleep(100);
    }
    long right = 0;
    for (int i = 0; i < 4; i++) {
        void *result;
        pthread_join(threads[i], &result);
        right += (long)result;
    }
    fprintf(stderr, "%ld stops\n", stops);
    printf("calls %ld\n", right);
    return 0;
}
"#;

/// Calls of a library in progress as its stop begins, some of which begin
/// during it, which no host may make (toolchain 7.7) and the runtime still
/// tolerates: a call counts itself before it looks whether the runtime
/// runs, so that the stop waits for it, or it sees the stop, waits for its
/// end and starts the runtime again, as a later call does. Every one ends
/// here; that none runs on a runtime a stop ends, in every order of its two
/// reads and the stop's steps, testing/models/tests/library_stop.to holds,
/// as no run makes those orders on demand. Two workers, so that each of the
/// hundreds of stops and starts joins and starts few threads where cores are
/// many and slow.
#[test]
fn a_library_stopped_as_its_host_calls_it_ends_every_call() {
    let dir = project("stops", &NAPS.replace("naps_", "stops_"));
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("stopper.c"), STOPPER).unwrap();
    let compiled =
        common::command("cc").args(["stopper.c", "-o", "stopper", "-lpthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libstops.dylib" } else { "out/libstops.so" });
    let child = common::command(dir.join("stopper"))
        .arg(&shared)
        .env("TONDO_WORKERS", "2")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let run = common::ended(child, "calls of a library stopped as they come");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "calls 400\n", "{}", String::from_utf8_lossy(&run.stderr));
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
}

const LEAVES: &str = r#"import std.console
import std.time

fn computes(): String {
    time.sleep(time.hours(1))
    "computed"
}

fn cleans(job: Join[String]) {
    _ = within time.seconds(60) { console.println("the task gave {job.wait()}") }
    console.println("not reached")
}

fn keeps(ready: Sender[Unit]) {
    let job = spawn computes()
    defer console.println("the other cleanup")
    defer cleans(job)
    ready.send(())
    time.sleep(time.hours(1))
}

/// Starts a task whose cleanup waits for another of its own.
pub extern fn leaves_start() {
    let (sender, receiver) = channel[Unit](1)
    spawn detached keeps(sender)
    _ = receiver.receive()
}
"#;

const LEAVER: &str = r#"#include <dlfcn.h>
#include <stdio.h>

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    void (*start)(void) = (void (*)(void))dlsym(library, "leaves_start");
    void (*stop)(void) = (void (*)(void))dlsym(library, "leaves_stop");
    for (int life = 0; life < 2; life++) {
        start();
        stop();
        printf("stopped\n");
    }
    return 0;
}
"#;

/// The end of a library's runtime cancels every task, also one that the
/// cleanup of another waits for, inside a `within`, which goes on until its
/// deadline: that task gives no value, so the cleanup ends there and the
/// next runs (language 11.15).
#[test]
fn a_library_that_stops_ends_a_cleanup_that_waits_for_a_task() {
    let dir = project("leaves", LEAVES);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("leaver.c"), LEAVER).unwrap();
    let compiled = common::command("cc").args(["leaver.c", "-o", "leaver"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libleaves.dylib" } else { "out/libleaves.so" });
    let child =
        common::command(dir.join("leaver")).arg(&shared).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let run = common::ended(child, "a library whose cleanup waits for a task");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "the other cleanup\nstopped\nthe other cleanup\nstopped\n",
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
}

const GIVER: &str = r#"import std.tasks
import std.time

fn computes(millis: Int) {
    let since = time.now()
    var n = 0
    for since.elapsed() < time.milliseconds(millis) {
        for _ in 0..1000 { n = (n * 7 + 1) % 1_000_003 }
    }
    assert(n >= 0)
}

fn quick() {}

/// Holds every worker with tasks that ask nothing while others wait, for which
/// the runtime asks the next checkpoint to give its worker away.
pub extern fn giver_hold() {
    for _ in 0..8 { spawn detached computes(60) }
    spawn detached quick()
}

/// Computes on the host's thread, with a checkpoint now and then.
pub extern fn giver_compute() {
    for _ in 0..20 {
        computes(1)
        tasks.checkpoint()
    }
}
"#;

const GIVES: &str = r#"#include <dlfcn.h>
#include <unistd.h>

int main(int argc, char **argv) {
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    ((void (*)(void))dlsym(library, "giver_hold"))();
    usleep(1500000);
    ((void (*)(void))dlsym(library, "giver_compute"))();
    ((void (*)(void))dlsym(library, "giver_stop"))();
    return 0;
}
"#;

/// A call of a library's goes on at a checkpoint on its host's thread, which is
/// no worker and has no place to give, though the runtime asked for one before
/// every worker came to rest: put in the queue, it was run by nobody. Time is
/// what is under test: a worker is held after some milliseconds, and the host
/// waits until they all rest.
#[test]
fn a_call_goes_on_at_a_checkpoint_while_the_workers_rest() {
    let dir = project("giver", GIVER);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("gives.c"), GIVES).unwrap();
    let compiled = common::command("cc").args(["gives.c", "-o", "gives"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libgiver.dylib" } else { "out/libgiver.so" });
    let mut host = common::command(dir.join("gives"));
    host.arg(&shared).env("TONDO_WORKERS", "2").stdout(Stdio::piped()).stderr(Stdio::piped());
    let run = common::ended(host.spawn().unwrap(), "a host whose call asks at a checkpoint");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
}

const ASKER: &str = r#"import std.console
import std.time

fn answers(out: Sender[String]) {
    out.send(console.readLine() ?? "nobody")
}

/// Prints, once the task that reads has had time to rest and its worker
/// with it, and waits for what that one reads.
pub extern fn asker_ask() {
    let (out, answer) = channel[String](1)
    spawn detached answers(out)
    let since = time.now()
    var n = 0
    for since.elapsed() < time.milliseconds(300) {
        for _ in 0..100_000 { n = (n * 7 + 1) % 1_000_003 }
    }
    assert(n >= 0)
    console.println("who is there?")
    console.println("it is {answer.receive() ?? "nobody"}")
}
"#;

const ASKS: &str = r#"#include <dlfcn.h>

int main(int argc, char **argv) {
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    ((void (*)(void))dlsym(library, "asker_ask"))();
    ((void (*)(void))dlsym(library, "asker_stop"))();
    return 0;
}
"#;

/// Builds the library `name` and its host, which calls it to print a question
/// and wait, and reads the question before it lets the host have the answer.
fn question_is_read_while_the_call_waits(name: &str, source: &str, asks: &str, after: &str, orders: &[Option<&str>]) {
    let dir = project(name, source);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("asks.c"), asks).unwrap();
    let compiled = common::command("cc").args(["asks.c", "-o", "asks", "-pthread"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(format!("out/lib{name}.{}", if cfg!(target_os = "macos") { "dylib" } else { "so" }));
    let said = dir.join("said");
    for order in orders {
        let mut host = common::command(dir.join("asks"));
        host.arg(&shared).envs(order.map(|seed| ("TONDO_RT_SCHEDULE", seed)));
        host.stdin(Stdio::piped()).stdout(std::fs::File::create(&said).unwrap()).stderr(Stdio::piped());
        let host = common::Started::new(host.spawn().unwrap());
        let says = |text: &str| std::fs::read_to_string(&said).unwrap() == text;
        let what = format!("the question of a call that waits, in the order {order:?}");
        common::until(&what, || says("who is there?\n").then_some(()));
        let mut host = host.take();
        host.stdin.take().unwrap().write_all(b"a friend\n").unwrap();
        let run = common::ended(host, "a host whose call waits");
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert!(says(&format!("who is there?\n{after}\n")));
    }
}

/// What a call of a library prints before it waits is delivered while it
/// waits, with every worker at rest and nobody else to look: the answer comes
/// only once the question was read.
#[test]
fn a_call_that_waits_delivers_what_it_printed() {
    question_is_read_while_the_call_waits("asker", ASKER, ASKS, "it is a friend", &[None]);
}

const SORTER: &str = r#"import std.console
import std.ffi
import std.sync

extern fn qsort(
    base: Pointer[ffi.Void],
    count: ffi.CSize,
    size: ffi.CSize,
    compare: extern fn(Pointer[ffi.Void], Pointer[ffi.Void]): ffi.CInt,
)

context Meet = {
    barrier: sync.Barrier = sync.Barrier(2)
}

pub extern fn sorter_meet(): Pointer[ffi.Void] {
    ffi.context(sync.Barrier(2))
}

unsafe fn meets(_: Pointer[ffi.Void], _: Pointer[ffi.Void]): ffi.CInt {
    _ = Meet.barrier.wait()
    0
}

/// Prints and waits below C, on the host's thread, for the other call.
pub extern fn sorter_ask(meet: Pointer[ffi.Void]) {
    with Meet { barrier: unsafe { ffi.fromContext[sync.Barrier](meet) } }
    console.println("who is there?")
    unsafe {
        let values = ffi.allocate[Int](2)
        values.write(1)
        values.offset(1).write(2)
        qsort(values.cast[ffi.Void](), 2u64, 8u64, meets)
        ffi.free(values)
    }
    console.println("somebody")
}

pub extern fn sorter_answer(meet: Pointer[ffi.Void]) {
    let barrier = unsafe { ffi.fromContext[sync.Barrier](meet) }
    _ = barrier.wait()
}
"#;

const SORTS: &str = r#"#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>

static void *library, *meet;

static void *answers(void *argument) {
    char line[64];
    if (fgets(line, sizeof line, stdin)) ((void (*)(void *))dlsym(library, "sorter_answer"))(meet);
    return argument;
}

int main(int argc, char **argv) {
    library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    meet = ((void *(*)(void))dlsym(library, "sorter_meet"))();
    pthread_t other;
    pthread_create(&other, NULL, answers, NULL);
    ((void (*)(void *))dlsym(library, "sorter_ask"))(meet);
    pthread_join(other, NULL);
    ((void (*)(void))dlsym(library, "sorter_stop"))();
    return 0;
}
"#;

/// So is what a call prints that waits below C, on its host's thread, in a
/// library that has spawned nothing and has no worker yet.
#[test]
fn a_call_that_waits_below_c_delivers_what_it_printed() {
    let orders = [None, Some("1"), Some("3")];
    question_is_read_while_the_call_waits("sorter", SORTER, SORTS, "somebody", &orders);
}

const LINES: &str = r#"import std.console
import std.time

fn rests() {
    time.sleep(time.hours(1))
}

/// Starts a task that rests, so that the scheduler is checked from here on.
pub extern fn lines_start() {
    spawn detached rests()
}

pub extern fn lines_print() {
    console.println("a line")
}

/// Prints, and computes for longer than output may wait.
pub extern fn lines_work() {
    console.println("a line before the work")
    let since = time.now()
    var n = 0
    for since.elapsed() < time.milliseconds(1500) {
        for _ in 0..100_000 { n = (n * 7 + 1) % 1_000_003 }
    }
    assert(n >= 0)
}
"#;

const PRINTER: &str = r#"#include <dlfcn.h>
#include <stdio.h>
#include <unistd.h>

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    ((void (*)(void))dlsym(library, "lines_start"))();
    for (int turn = 0; turn < 2; turn++) {
        ((void (*)(void))dlsym(library, "lines_print"))();
        usleep(1500000);
    }
    ((void (*)(void))dlsym(library, "lines_work"))();
    printf("the host goes on\n");
    ((void (*)(void))dlsym(library, "lines_stop"))();
    return 0;
}
"#;

/// What a call of a library prints is delivered as the call returns, and the
/// scheduler's check then finds nothing left to deliver, however long the host
/// goes without another call. By the second call every worker rests, and none
/// is to stop and look at the output again. A call that prints and computes on
/// has something to do, and is let finish. Time is what is under test: the check
/// allows half a second to output that waits.
#[test]
fn a_library_that_printed_leaves_nothing_to_deliver() {
    let dir = project("lines", LINES);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("printer.c"), PRINTER).unwrap();
    let compiled = common::command("cc").args(["printer.c", "-o", "printer"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/liblines.dylib" } else { "out/liblines.so" });
    let mut host = common::command(dir.join("printer"));
    host.arg(&shared).env("TONDO_CHECK_SCHEDULER", "1").stdout(Stdio::piped()).stderr(Stdio::piped());
    let run = common::ended(host.spawn().unwrap(), "a host whose library printed");
    let errors = String::from_utf8_lossy(&run.stderr);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "a line\na line\na line before the work\nthe host goes on\n",
        "{errors}"
    );
    assert!(run.status.success(), "{errors}");
}

const AGAIN: &str = r#"import std.console
import std.time

fn worker(turn: Int, started: Sender[Unit]) {
    let again = started.copy()
    defer {
        spawn detached worker(turn + 1, again)
    }
    console.println("worker {turn}")
    if turn == 1 {
        started.send(())
    }
    time.sleep(time.hours(1))
}

/// Starts a worker that starts itself again as it ends.
pub extern fn again_start() {
    let (started, starts) = channel[Unit](1)
    spawn detached worker(1, started)
    _ = starts.receive()
}
"#;

/// A detached worker that starts itself again in its `defer` does not keep the
/// end of a library's runtime, which goes by rounds as that of a program: in the
/// third the next one does not start (language 11.11). In the library's next
/// life a worker starts as in the first.
#[test]
fn a_library_that_stops_ends_a_worker_that_starts_itself_again() {
    let dir = project("again", AGAIN);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("leaver.c"), LEAVER.replace("leaves_", "again_")).unwrap();
    let compiled = common::command("cc").args(["leaver.c", "-o", "leaver"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libagain.dylib" } else { "out/libagain.so" });
    // Free, and in the orders that two seeds give, where the thread that stops it
    // runs its tasks.
    for seed in [None, Some("0"), Some("5")] {
        let mut leaver = common::command(dir.join("leaver"));
        leaver.arg(&shared).envs(seed.map(|seed| ("TONDO_RT_SCHEDULE", seed)));
        let child = leaver.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let run = common::ended(child, &format!("a library whose worker starts itself again, seed {seed:?}"));
        let life = "worker 1\nworker 2\nworker 3\nstopped\n";
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(String::from_utf8_lossy(&run.stdout), life.repeat(2), "seed {seed:?}: {stderr}");
        assert!(run.status.success(), "seed {seed:?}: {stderr}");
    }
}

const FAILS: &str = r#"import std.console
import std.time

fn fails(ready: Sender[Unit]) {
    defer console.println("the other cleanup")
    defer {
        ready.send(())
        time.sleep(time.hours(1))
        console.println("not reached")
    }
    panic("in a library")
}

/// Starts a task that panics, and whose first cleanup never ends.
pub extern fn fails_start() {
    let (sender, receiver) = channel[Unit](1)
    spawn detached fails(sender)
    _ = receiver.receive()
}
"#;

/// The end of a library's runtime cancels also a task whose own panic ends
/// the process, which nothing else but a signal cancels: the cleanup that
/// waits ends there, the next runs, and the process ends as the panic says,
/// with the host in the stop.
#[test]
fn a_library_that_stops_ends_the_cleanups_of_a_panic() {
    let dir = project("fails", FAILS);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("leaver.c"), LEAVER.replace("leaves_", "fails_")).unwrap();
    let compiled = common::command("cc").args(["leaver.c", "-o", "leaver"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libfails.dylib" } else { "out/libfails.so" });
    let child =
        common::command(dir.join("leaver")).arg(&shared).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let run = common::ended(child, "a library stopped in the cleanups of a panic");
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(String::from_utf8_lossy(&run.stdout), "the other cleanup\n", "{stderr}");
    assert_eq!(run.status.code(), Some(101), "{stderr}");
}

const CHECKED: &str = r#"import std.diagnostics
import std.time

fn checks(): Int {
    diagnostics.metrics().find(each => each.name == "scheduler.checks").map(each => each.value) ?? -1
}

/// Whether the scheduler's checker looks in this life of the runtime: the
/// call waits, which starts the workers and the checker with them, until
/// the checker's looks move, for ten seconds at most.
pub extern fn checked_looks(): Bool {
    let before = checks()
    let deadline = time.now()
    for checks() == before and deadline.elapsed() < time.seconds(10) {
        time.sleep(time.milliseconds(1))
    }
    checks() > before
}
"#;

const CHECKER: &str = r#"#include <dlfcn.h>
#include <stdbool.h>
#include <stdio.h>

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    bool (*looks)(void) = (bool (*)(void))dlsym(library, "checked_looks");
    void (*stop)(void) = (void (*)(void))dlsym(library, "checked_stop");
    for (int life = 0; life < 3; life++) {
        printf("%s\n", looks() ? "checked" : "not checked");
        stop();
    }
    return 0;
}
"#;

/// The scheduler's checker, asked for, runs in each life of a library's
/// runtime: its looks, which only it makes, move in each.
#[test]
fn a_library_s_runtime_is_checked_in_each_of_its_lives() {
    let dir = project("checked", CHECKED);
    let built = tondo(&dir, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("checker.c"), CHECKER).unwrap();
    let compiled = common::command("cc").args(["checker.c", "-o", "checker"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let shared = dir.join(if cfg!(target_os = "macos") { "out/libchecked.dylib" } else { "out/libchecked.so" });
    let child = common::command(dir.join("checker"))
        .arg(&shared)
        .env("TONDO_WORKERS", "1")
        .env("TONDO_CHECK_SCHEDULER", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let run = common::ended(child, "a library's three lives");
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "checked\nchecked\nchecked\n",
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
}

/// A program loads a library as it runs (standard library 19.3): by its
/// path from the current directory, or by its name where the system looks;
/// it calls a function of it, asks for what it publishes, closes it, and
/// is told why when it cannot. A static build loads none.
#[test]
fn a_program_loads_a_library_as_it_runs() {
    let plugin = project(
        "plugin",
        "import std.ffi\n\n/// Twice a number.\npub extern fn plugin_twice(n: ffi.CLong): ffi.CLong {\n    n * 2\n}\n",
    );
    let built = tondo(&plugin, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let host = project("host", "");
    std::fs::remove_file(host.join("src/host.to")).unwrap();
    // A value the C library publishes, where it publishes it by this name.
    let environ = if cfg!(target_os = "linux") {
        "    let environment = unsafe { program.pointer[UInt64](\"environ\")? }\n    console.println(\"{unsafe { environment.read() } != 0u64}\")\n"
    } else {
        "    console.println(\"true\")\n"
    };
    let program = format!(
        r#"import std.console
import std.ffi
import std.os

fn asked(found: Bool ! ffi.LibraryError): String {{
    match found {{
        ok(_) => "ok"
        err(ffi.LibraryError.NotLoaded(why)) => "not loaded: {{why.length() > 0}}"
        err(error) => "{{error}}"
    }}
}}

fn main(): !ffi.LibraryError {{
    let file = "../plugin/out/{{ffi.libraryFileName("plugin")}}"
    let plugin = ffi.Library.open(file)?
    let twice = unsafe {{ plugin.function[extern fn(ffi.CLong): ffi.CLong]("plugin_twice")? }}
    console.println("{{unsafe {{ twice(21) }}}} {{plugin.has("plugin_twice")}} {{plugin.has("plugin_thrice")}}")
    console.println("{{plugin.path().endsWith(ffi.libraryFileName("plugin"))}} {{unsafe {{ twice.raw()(2) }}}}")
    let named = ffi.Library.named("plugin")?
    let found = unsafe {{ named.function[extern fn(ffi.CLong): ffi.CLong]("plugin_twice")? }}
    console.println("{{unsafe {{ found(4) }}}}")
    let missing = unsafe {{ plugin.function[extern fn(): ffi.CInt]("plugin_thrice") }}
    console.println(asked(missing.map((_) {{ true }})))
    console.println(asked(ffi.Library.open("nowhere.so").map((_) {{ true }})))
    console.println(asked(ffi.Library.open("src/main.to").map((_) {{ true }})))
    let program = ffi.Library.program()
    console.println("{{program.has("strlen")}}")
    // A C function of it that fails with the system's error number.
    let change = unsafe {{ program.function[extern fn(ffi.CString): ffi.CInt ! os.Errno]("chdir")? }}
    console.println("{{unsafe {{ change("/no/such") }}}} {{unsafe {{ change.raw()(".") }}}}")
    // And as `toFunction` gives it, from its address.
    let address = unsafe {{ program.pointer[UInt8]("chdir")?.address() }}
    let fromAddress = unsafe {{ address.toFunction[extern fn(ffi.CString): ffi.CInt ! os.Errno]() }}
    console.println("{{unsafe {{ fromAddress("/no/such") }}}}")
{environ}    unsafe {{ plugin.close()? }}
    console.println("{{plugin.has("plugin_twice")}}")
    console.println(asked(unsafe {{ plugin.function[extern fn(): ffi.CInt]("plugin_twice") }}.map((_) {{ true }})))
    console.println(asked(unsafe {{ plugin.close() }}.map((_) {{ true }})))
    console.println(asked(unsafe {{ program.close() }}.map((_) {{ true }})))
}}
"#
    );
    std::fs::write(host.join("src/main.to"), program).unwrap();
    let built = tondo(&host, &["build", "--output", "host"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let search = if cfg!(target_os = "macos") { "DYLD_LIBRARY_PATH" } else { "LD_LIBRARY_PATH" };
    let run = common::command(host.join("host")).current_dir(&host).env(search, plugin.join("out")).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "42 true false\ntrue 4\n8\nthe library publishes no `plugin_thrice`\nnot loaded: true\nnot loaded: true\ntrue\nerr(os error 2: No such file or directory) ok(0)\nerr(os error 2: No such file or directory)\ntrue\nfalse\nthe library was closed\nthe library was closed\nthe library was not unloaded: the program itself is never unloaded\n",
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    // `function` takes an `extern fn` type.
    std::fs::write(host.join("src/main.to"), "import std.ffi\n\nfn main() {\n    let program = ffi.Library.program()\n    _ = unsafe { program.function[Int](\"strlen\") }\n}\n").unwrap();
    let checked = tondo(&host, &["check"]);
    let said = String::from_utf8_lossy(&checked.stderr);
    assert!(said.contains("E1104") && said.contains("its type argument is an `extern fn(...)`"), "{said}");
    // A static executable loads no library.
    if cfg!(target_os = "linux") {
        std::fs::write(host.join("src/main.to"), "import std.ffi\n\nfn main() {\n    _ = ffi.Library.program()\n}\n")
            .unwrap();
        let built = tondo(&host, &["build", "--static", "--output", "static"]);
        assert!(String::from_utf8_lossy(&built.stderr).contains("a static executable loads no library"));
        let machine = if cfg!(target_arch = "aarch64") { "aarch64-linux" } else { "x86_64-linux" };
        let built = tondo(&host, &["build", "--target", machine, "--output", "static"]);
        assert!(String::from_utf8_lossy(&built.stderr).contains("and a build with --target"));
    }
}

/// Loads each `<file>:<name>` of its arguments, one beside the others, calls
/// its `<name>_sum`, which waits for a task, and then ends and unloads them.
#[cfg(target_os = "linux")]
const SEVERAL: &str = r#"#include <dlfcn.h>
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    void *libraries[16];
    char name[64];
    setvbuf(stdout, NULL, _IONBF, 0);
    for (int i = 1; i < argc; i++) {
        char *of = strchr(argv[i], ':');
        *of++ = 0;
        libraries[i] = dlopen(argv[i], RTLD_NOW | RTLD_LOCAL);
        if (!libraries[i]) {
            printf("library %d: %s\n", i, dlerror());
            return 1;
        }
        argv[i] = of;
    }
    for (int round = 0; round < 2; round++) {
        for (int i = 1; i < argc; i++) {
            snprintf(name, sizeof name, "%s_sum", argv[i]);
            printf("%s %lld\n", argv[i], ((long long (*)(long long))dlsym(libraries[i], name))(100 * i));
        }
    }
    for (int i = 1; i < argc; i++) {
        snprintf(name, sizeof name, "%s_stop", argv[i]);
        ((void (*)(void))dlsym(libraries[i], name))();
        printf("%s stopped, closed %d\n", argv[i], dlclose(libraries[i]));
    }
    return 0;
}
"#;

/// A process loads several Tondo libraries as it runs, different ones and a
/// copy of one, each with a runtime of its own (toolchain 7.7); and libraries
/// of its own that link Tondo's static ones. glibc keeps little room for
/// thread-local variables of the initial-exec model, which one library with
/// any fills: the second was refused there, and of the host's own the first.
#[cfg(target_os = "linux")]
#[test]
fn a_process_loads_several_libraries() {
    let dir = project("loadsSeveral", "");
    for name in ["first", "second"] {
        let source = format!(
            "import std.time\n\n/// The sum of 1 to `n`, made by a task after a pause.\n\
             pub extern fn {name}_sum(n: Int64): Int64 {{\n    let job = spawn total(n)\n    job.wait()\n}}\n\n\
             fn total(n: Int64): Int64 {{\n    time.sleep(time.milliseconds(2))\n    n * (n + 1) / 2\n}}\n"
        );
        let built = tondo(&project(name, &source), &["build", "--library", "--output", "../loadsSeveral"]);
        let said = String::from_utf8_lossy(&built.stdout).into_owned();
        assert!(built.status.success(), "{said}{}", String::from_utf8_lossy(&built.stderr));
        // A library of the host's, with Tondo's static one in it.
        let host = format!(
            "#include \"{name}.h\"\nlong long host_{name}_sum(long long n) {{ return {name}_sum(n); }}\n\
             void host_{name}_stop(void) {{ {name}_stop(); }}\n"
        );
        std::fs::write(dir.join(format!("host_{name}.c")), host).unwrap();
        let line = said.lines().find_map(|line| line.strip_prefix("or the static one: cc app.c ")).unwrap();
        let compiled = common::command("cc")
            .args(["-shared", "-fPIC", &format!("host_{name}.c"), "-o", &format!("libhost_{name}.so")])
            .args(line.split(' '))
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    }
    std::fs::copy(dir.join("libfirst.so"), dir.join("libcopy.so")).unwrap();
    std::fs::write(dir.join("several.c"), SEVERAL).unwrap();
    let compiled = common::command("cc").args(["several.c", "-o", "load", "-ldl"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let mut several = vec![
        (
            vec!["./libfirst.so:first", "./libsecond.so:second", "./libcopy.so:first"],
            "first 5050\nsecond 20100\nfirst 45150\n",
        ),
        (
            vec!["./libhost_first.so:host_first", "./libhost_second.so:host_second"],
            "host_first 5050\nhost_second 20100\n",
        ),
    ];
    // One of many units has names that only Tondo's linker leaves undefined.
    if env!("TONDO_RUNTIME_IS_FAST") == "true" {
        several.pop();
    }
    for (libraries, sums) in several {
        let run = common::command(dir.join("load")).args(&libraries).current_dir(&dir).output().unwrap();
        let ends: String =
            libraries.iter().map(|l| format!("{} stopped, closed 0\n", l.split_once(':').unwrap().1)).collect();
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            format!("{sums}{sums}{ends}"),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(run.status.success(), "{:?}", run.status);
    }
}

/// The library of `a_handler_of_a_library_allocates_nothing`.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const PROFILED: &str = r#"import std.process
import std.profile
import std.time

/// Profiles the process for `ms` milliseconds. The size of the profile.
pub extern fn profiled_run(ms: Int64): Int64 {
    let cpu = profile.startCpu()
    time.sleep(time.milliseconds(ms))
    cpu.stop().pprof().length()
}

fn hear(signals: Receiver[process.Signal]) {
    for _ in signals {}
}

/// Brings the thread that calls it into the library, which hears SIGTERM from
/// then on, rather than be cancelled by it.
pub extern fn profiled_enter(): Int64 {
    spawn detached hear(process.signals(process.Signal.Terminate))
    1
}
"#;

/// Its host, which does one of three things with it, by name.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const PROFILER: &str = r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

static long long (*run)(long long), (*enter)(void);
static volatile int done, touched, heard;
static __thread volatile int in_handler;

/* The libraries' own way to a thread-local on x86-64, which allocates at a
   thread's first touch. */
void *__tls_get_addr(size_t *where) {
    static void *(*real)(size_t *);
    if (!real) {
        real = (void *(*)(size_t *))dlsym(RTLD_NEXT, "__tls_get_addr");
    }
    if (in_handler) {
        touched++;
    }
    return real(where);
}

static __thread char *page;

static void good(int signal) {
    heard++;
    if (signal == SIGSEGV) {
        mprotect(page, 4096, PROT_READ | PROT_WRITE);
    }
}

/* Each signal, over and over, while the library profiles. */
static void *signals(void *enters) {
    if (enters) {
        enter();
    }
    page = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    while (!done) {
        mprotect(page, 4096, PROT_NONE);
        in_handler = 1;
        raise(SIGPROF);
        raise(SIGTERM);
        raise(SIGABRT);
        *(volatile char *)page = 1;
        in_handler = 0;
        usleep(100);
    }
    return NULL;
}

static void *allocates(void *nothing) {
    void *kept[64] = { 0 };
    unsigned random = 1;
    for (int i = 0; i < 40000; i++) {
        random = random * 1103515245 + 12345;
        int at = (random >> 16) % 64;
        free(kept[at]);
        kept[at] = malloc(2000 + (random >> 8) % 60000);
    }
    for (int i = 0; i < 64; i++) {
        free(kept[i]);
    }
    return nothing;
}

static void *starts(void *nothing) {
    while (!done) {
        pthread_t thread;
        pthread_create(&thread, NULL, allocates, NULL);
        pthread_join(thread, NULL);
    }
    return nothing;
}

/* C's own check of the heap aborts, with its lock held. */
static void *breaks(void *nothing) {
    char *a = malloc(3000), *b = malloc(3000), *c = malloc(3000);
    memset(a, c != NULL, 3000);
    *(size_t *)(b - 8) = 0x10000001;
    free(a);
    free(b);
    return nothing;
}

int main(int argc, char **argv) {
    void *(*does)(void *) = !strcmp(argv[1], "signals") ? signals : !strcmp(argv[1], "allocates") ? starts : breaks;
    int signals_too[] = { SIGPROF, SIGTERM, SIGABRT, SIGSEGV };
    for (int i = 0; does != breaks && i < 4; i++) {
        signal(signals_too[i], good);
    }
    alarm(40);
    void *library = dlopen("./libprofiled.so", RTLD_NOW);
    run = (long long (*)(long long))dlsym(library, "profiled_run");
    enter = (long long (*)(void))dlsym(library, "profiled_enter");
    pthread_t threads[4];
    enter();
    for (long i = 0; i < 4; i++) {
        pthread_create(&threads[i], NULL, does, i % 2 ? library : NULL);
    }
    printf("profiled %d", run(1000) > 0);
    done = 1;
    for (int i = 0; i < 4; i++) {
        pthread_join(threads[i], NULL);
    }
    printf(" heard %d touched %d\n", heard > 0, touched);
    return 0;
}
"#;

/// A handler of a library's that `dlopen` loaded touches no thread-local as
/// its other code does, in a thread that never called the library or in one
/// that did: with glibc that may call C's `malloc` or `free`, whose lock the
/// thread that the signal interrupted may hold, and it waits for itself for
/// good. So do threads that only allocate while the library profiles, and an
/// abort of C's own, whose heap is broken.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn a_handler_of_a_library_allocates_nothing() {
    use std::os::unix::process::ExitStatusExt;
    let dir = project("profiled", PROFILED);
    let built = tondo(&dir, &["build", "--library", "--output", "."]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    std::fs::write(dir.join("host.c"), PROFILER).unwrap();
    let compiled = common::command("cc")
        .args(["-rdynamic", "host.c", "-o", "host", "-lpthread", "-ldl"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let runs = [
        ("signals", "profiled 1 heard 1 touched 0\n", None),
        ("allocates", "profiled 1 heard 0 touched 0\n", None),
        ("breaks", "", Some(libc::SIGABRT)),
    ];
    for (does, says, ends_by) in runs {
        let child = common::command(dir.join("host"))
            .arg(does)
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let run = common::ended(child, "a host whose library's handlers run");
        let said = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.signal(), ends_by, "{does}: {:?} {said}", run.status);
        assert_eq!(String::from_utf8_lossy(&run.stdout), says, "{does}: {:?} {said}", run.status);
    }
}

/// A host with handlers of its own that does what its arguments say, a step
/// each, on the libraries of a letter in its directory.
const HANDLERS: &str = r#"#include <dlfcn.h>
#include <signal.h>
#include <string.h>
#include <sys/mman.h>

#ifdef __APPLE__
#define ENDING ".dylib"
#else
#define ENDING ".so"
#endif

static const int SIGNALS[] = { SIGSEGV, SIGBUS, SIGABRT, SIGTERM };
static struct sigaction before[4];
static void *libraries[128];
static char *page;
static volatile int quiet, racing, faults, armed;

static void said(const char *text) {
    if (!quiet) {
        write(1, text, strlen(text));
    }
}

/* The host's first handler makes the page that faulted good. */
static void first(int signal, siginfo_t *info, void *context) {
    (void)signal, (void)info, (void)context;
    said(" first");
    mprotect(page, 4096, PROT_READ | PROT_WRITE);
}

#ifdef __linux__
/* The libraries' too: armed, a SIGTERM comes to a thread as it first asks for
   its handler or puts one. */
int sigaction(int signal, const struct sigaction *to, struct sigaction *from) {
    static int (*real)(int, const struct sigaction *, struct sigaction *);
    if (!real) {
        real = (int (*)(int, const struct sigaction *, struct sigaction *))dlsym(RTLD_NEXT, "sigaction");
    }
    int answer = real(signal, to, from);
    if (signal == SIGTERM && armed) {
        armed = 0;
        raise(SIGTERM);
    }
    return answer;
}
#endif

/* Its second gives each signal to the one that was there when it was set, if
   there was one. */
static void second(int signal, siginfo_t *info, void *context) {
    said(" second");
    for (int i = 0; i < 4; i++) {
        if (SIGNALS[i] == signal && before[i].sa_handler != SIG_DFL) {
            before[i].sa_sigaction(signal, info, context);
        }
    }
}

static void set(void (*handler)(int, siginfo_t *, void *), struct sigaction *old) {
    struct sigaction action = { 0 };
    action.sa_sigaction = handler;
    action.sa_flags = SA_SIGINFO;
    for (int i = 0; i < 4; i++) {
        sigaction(SIGNALS[i], &action, old ? &old[i] : NULL);
    }
}

static void fault(void) {
    mprotect(page, 4096, PROT_NONE);
    *(volatile char *)page = 1;
}

static void *race(void *nothing) {
    while (racing) {
        fault();
        faults++;
    }
    return nothing;
}

static void *of(char letter, const char *function) {
    char name[64];
    snprintf(name, sizeof name, "%c_%s", letter, function);
    return dlsym(libraries[(int)letter], name);
}

static void load(char letter) {
    char file[64];
    snprintf(file, sizeof file, "./lib%c%s", letter, ENDING);
    if (!libraries[(int)letter] && !(libraries[(int)letter] = dlopen(file, RTLD_NOW | RTLD_LOCAL))) {
        printf("%s\n", dlerror());
        _exit(1);
    }
    ((long long (*)(void))of(letter, "hear"))();
}

static void *stop(void *letter) {
    ((void (*)(void))of(*(char *)letter, "stop"))();
    return NULL;
}

static void unload(char letter) {
    dlclose(libraries[(int)letter]);
    libraries[(int)letter] = NULL;
}

static void stop_all(char *letters) {
    pthread_t threads[8];
    int count = strlen(letters);
    for (int i = 0; i < count; i++) {
        pthread_create(&threads[i], NULL, stop, &letters[i]);
    }
    for (int i = 0; i < count; i++) {
        pthread_join(threads[i], NULL);
    }
}

/* Whose handler each signal has. */
static void whose(void) {
    for (int i = 0; i < 4; i++) {
        struct sigaction now;
        Dl_info in;
        sigaction(SIGNALS[i], NULL, &now);
        if (now.sa_sigaction == first || now.sa_sigaction == second) {
            printf(" %s", now.sa_sigaction == first ? "first" : "second");
        } else if (now.sa_handler == SIG_DFL || now.sa_handler == SIG_IGN) {
            printf(" none");
        } else if (dladdr((void *)now.sa_sigaction, &in)) {
            /* The file's name: macOS gives its whole path. */
            const char *file = strrchr(in.dli_fname, '/');
            printf(" %c", strstr(file ? file : in.dli_fname, "lib")[3]);
        } else {
            printf(" unmapped");
        }
    }
}

int main(int argc, char **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    page = mmap(NULL, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANON, -1, 0);
    set(first, NULL);
    for (int i = 1; i < argc; i++) {
        char *step = argv[i], letter = step[strlen(step) - 1];
        printf("%s:", step);
        if (!strncmp(step, "load", 4)) {
            load(letter);
        } else if (!strncmp(step, "stop", 4)) {
            char file[64];
            snprintf(file, sizeof file, "./lib%c%s", letter, ENDING);
            stop(&letter);
            unload(letter);
            void *still = dlopen(file, RTLD_NOW | RTLD_NOLOAD);
            printf(still ? " loaded" : " unloaded");
            if (still) {
                dlclose(still);
            }
        } else if (!strcmp(step, "set")) {
            set(second, before);
        } else if (!strcmp(step, "unset")) {
            for (int s = 0; s < 4; s++) {
                sigaction(SIGNALS[s], &before[s], NULL);
            }
        } else if (!strncmp(step, "later", 5)) {
            /* A library of a later Tondo asks in a form this one lacks. */
            int (*asks)(unsigned, int, size_t, void *, size_t *) =
                (int (*)(unsigned, int, size_t, void *, size_t *))dlsym(libraries[(int)letter], "tondo_library_handlers");
            size_t under = 7;
            printf(" %d %zu", asks(2, SIGSEGV, (size_t)first, before, &under), under);
        } else if (!strcmp(step, "race")) {
            /* All end at once, while the host faults; and are unloaded once
               no fault is in their handlers. */
            quiet = 1;
            for (int round = 0; round < 8; round++) {
                char letters[] = "abc";
                pthread_t thread;
                load('a'), load('b'), load('c');
                racing = 1;
                pthread_create(&thread, NULL, race, NULL);
                stop_all(letters);
                racing = 0;
                pthread_join(thread, NULL);
                unload('a'), unload('b'), unload('c');
            }
            quiet = 0;
            printf(faults ? " faulted" : " no fault");
        } else if (!strcmp(step, "default")) {
            signal(SIGTERM, SIG_DFL);
        } else if (!strncmp(step, "deep", 4)) {
            /* With no handler left, the library starts again. */
            for (int s = 0; s < 4; s++) {
                signal(SIGNALS[s], SIG_DFL);
            }
            load(letter);
            ((long long (*)(void))of(letter, "deep"))();
        } else if (!strncmp(step, "again", 5)) {
            armed = 1;
            load(letter);
        } else if (!strcmp(step, "term")) {
            raise(SIGTERM);
        }
        if (strcmp(step, "race")) {
            whose();
        }
        printf(" |");
        fault();
        raise(SIGABRT);
        printf("\n");
    }
    return 0;
}
"#;

/// Libraries of Tondo in one process end in any order, and each leaves the
/// handlers of signals as if it had not come (toolchain 7.7): the one put
/// first is under the others', which keep it as the one before. Over a handler
/// that the host put later, which may keep a library's, that library stays
/// loaded, and passes each signal on. A fault of the host's comes to its own
/// handlers each time.
#[test]
fn libraries_that_end_in_any_order_leave_the_hosts_handlers() {
    let dir = project("handlers", "");
    for name in ["a", "b", "c"] {
        let source = format!(
            "import std.process\n\n/// Hears SIGTERM, from now to the library's end.\n\
             pub extern fn {name}_hear(): Int64 {{\n    _ = process.signals(process.Signal.Terminate)\n    1\n}}\n\n\
             /// Uses all of a task's stack.\n\
             pub extern fn {name}_deep(): Int64 {{\n    let job = spawn deep(1_000_000_000)\n    job.wait()\n}}\n\n\
             fn deep(n: Int64): Int64 {{\n    if n == 0 {{ 0 }} else {{ 1 + deep(n - 1) * 3 % 7 }}\n}}\n"
        );
        let built = tondo(&project(name, &source), &["build", "--library", "--output", "../handlers"]);
        let said = String::from_utf8_lossy(&built.stdout).into_owned();
        assert!(built.status.success(), "{said}{}", String::from_utf8_lossy(&built.stderr));
    }
    std::fs::write(dir.join("host.c"), format!("#define _GNU_SOURCE\n{WATCHED_STOP}{HANDLERS}")).unwrap();
    let compiled = common::command("cc")
        .args(["-rdynamic", "host.c", "-o", "host", "-lpthread", "-ldl"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let ran = |steps: Vec<&str>| {
        let child = common::command(dir.join("host"))
            .args(steps)
            .current_dir(&dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        common::ended(child, "a host of several libraries")
    };
    // The steps, and what each says, where it is known.
    let holds = |steps: &[(&str, &str)]| {
        let run = ran(steps.iter().map(|(step, _)| *step).collect());
        let (out, said) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        let mut lines = out.lines();
        for (step, says) in steps {
            let line = lines.next().unwrap_or_default();
            assert!(says.is_empty() || line == format!("{step}:{says}"), "{step}:{says}\n{out}{:?} {said}", run.status);
        }
        assert!(run.status.success(), "{:?} {said}", run.status);
    };
    // As in `a_library_that_tondo_built_ends_and_unloads`.
    let kept = cfg!(any(target_os = "macos", target_env = "musl"));
    let gone = if kept { "loaded" } else { "unloaded" };
    for order in ["ab", "ba", "abc", "acb", "bac", "bca", "cab", "cba"] {
        let mut on: Vec<char> = Vec::new();
        let mut steps: Vec<(String, String)> = Vec::new();
        let whose = |on: &[char]| {
            let top = on.last().map_or("first".to_string(), |letter| letter.to_string());
            format!(" {top} {top} {top} {top} | first first")
        };
        for letter in ['a', 'b', 'c'].into_iter().take(order.len()) {
            on.push(letter);
            steps.push((format!("load {letter}"), whose(&on)));
        }
        for letter in order.chars() {
            on.retain(|&each| each != letter);
            steps.push((format!("stop {letter}"), format!(" {gone}{}", whose(&on))));
        }
        holds(&steps.iter().map(|(step, says)| (step.as_str(), says.as_str())).collect::<Vec<_>>());
    }
    let ended = format!(" {gone} second second second second | second first second first");
    let last = format!(" {gone} first first first first | first first");
    // The host's own handler between two libraries', which end in both orders.
    let first_stays = " loaded b b b b | second first second first";
    let stays = " loaded second second second second | second first second first";
    holds(&[
        ("load a", " a a a a | first first"),
        ("set", " second second second second | second first second first"),
        ("load b", " b b b b | second first second first"),
        ("later b", " 0 7 b b b b | second first second first"),
        ("stop a", first_stays),
        ("stop b", &ended),
        ("term", " second first second second second second | second first second first"),
        // It starts again under the host's, and once that one is gone it goes.
        ("load a", " second second second second | second first second first"),
        ("stop a", stays),
        ("load a", " second second second second | second first second first"),
        ("unset", " a a a a | first first"),
        ("stop a", &last),
    ]);
    holds(&[
        ("load a", " a a a a | first first"),
        ("set", " second second second second | second first second first"),
        // Hears again, from under the host's.
        ("load a", " second second second second | second first second first"),
        ("load b", " b b b b | second first second first"),
        ("stop b", &ended),
        ("stop a", stays),
        ("term", " second first second second second second | second first second first"),
    ]);
    // Over nothing, the ended one's does nothing under the host's, which goes on.
    holds(&[
        ("default", " first first first none | first first"),
        ("load a", " a a a a | first first"),
        ("set", " second second second second | second first second first"),
        ("stop a", stays),
        ("term", " second second second second second | second first second first"),
    ]);
    if cfg!(target_os = "linux") {
        // A signal that comes as it starts again, under the host's, comes once.
        holds(&[
            ("load a", " a a a a | first first"),
            ("set", " second second second second | second first second first"),
            ("stop a", stays),
            ("again a", " second second second second second | second first second first"),
        ]);
    }
    // One that starts again where nobody's handler is left reports its faults.
    let run = ran(vec!["load a", "set", "stop a", "deep a"]);
    let said = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success() && said.contains("fatal: stack overflow"), "{:?} {said}", run.status);
    holds(&[
        // One whose tries end leaves its handler, which its next end takes out.
        ("race", " faulted | first first"),
        ("load a", ""),
        ("load b", ""),
        ("load c", ""),
        ("stop a", ""),
        ("stop b", ""),
        ("stop c", &last),
    ]);
}

/// A program that hears a signal after its plugin does unloads the plugin all
/// the same, each time: its own handler never calls the one before it. So it
/// does under the handler of another plugin, loaded before the first is
/// closed, as in a reload.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn a_program_that_hears_a_signal_unloads_its_plugin() {
    let hears = "import std.process\n\n/// Hears SIGTERM.\npub extern fn hears_one(): Int64 {\n    \
                 _ = process.signals(process.Signal.Terminate)\n    1\n}\n";
    let plugin = project("hears", hears);
    let built = tondo(&plugin, &["build", "--library", "--output", "out"]);
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let program = r#"import std.console
import std.env
import std.ffi
import std.fs
import std.process

fn hearing(path: String): ffi.Library ! ffi.LibraryError {
    let library = unsafe { ffi.Library.openUnloadable(path) }?
    let one = unsafe { library.function[extern fn(): Int64]("hears_one") }?
    _ = unsafe { one.raw()() }
    library
}

fn loaded(name: String): Bool ! fs.FsError {
    fs.readText("/proc/self/maps")?.contains(name)
}

fn main(): !(ffi.LibraryError | fs.FsError) {
    let old = hearing(env.args()[0])?
    _ = process.signals(process.Signal.Terminate)
    let new = hearing(env.args()[1])?
    unsafe { old.close() }?
    console.println("the old one loaded still: {loaded("libhears")?}")
    unsafe { new.close() }?
    console.println("the new one loaded still: {loaded("libnewer")?}")
    for _ in 0..3 {
        let library = hearing(env.args()[0])?
        _ = process.signals(process.Signal.Terminate)
        unsafe { library.close() }?
        console.println("loaded still: {loaded("libhears")?}")
    }
}
"#;
    let host = project("hearer", program);
    let (old, new) = (plugin.join("out/libhears.so"), plugin.join("out/libnewer.so"));
    std::fs::copy(&old, &new).unwrap();
    let run = tondo(&host, &["run", "src/hearer.to", "--", old.to_str().unwrap(), new.to_str().unwrap()]);
    let said = String::from_utf8_lossy(&run.stderr);
    let expected = format!(
        "the old one loaded still: false\nthe new one loaded still: false\n{}",
        "loaded still: false\n".repeat(3)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), expected, "{said}");
}

/// Tells mimalloc of two pages where an arm64 host's kernel puts memory,
/// the second at the end of its 48 bits, and looks them up.
#[cfg(target_os = "linux")]
const HIGH_PAGES: &str = r#"#include "static.c"
#include <stdio.h>

int main(void) {
    mi_free(mi_malloc(1));
    const uintptr_t places[] = { 0xff31f70d0000, 0xffffffff0000 };
    for (int i = 0; i < 2; i++) {
        mi_page_t page = { 0 };
        page.page_start = (uint8_t *)places[i];
        page.block_size = 64;
        page.reserved = 1;
        printf("kept %d", _mi_page_map_register(&page));
        printf(" found %d", _mi_safe_ptr_page(page.page_start) == &page);
        _mi_page_map_unregister(&page);
        printf(" gone %d\n", _mi_safe_ptr_page(page.page_start) == NULL);
    }
    return 0;
}
"#;

/// The allocator takes memory at any address of 48 bits, on x86-64 too,
/// whose own end at 47: qemu gives a program of x86-64 those of an arm64
/// host's kernel, and a library, whose first block the system puts where it
/// likes, ended there with `memory allocation of 51 bytes failed`. No run on
/// a processor of x86-64 gets such an address, so the allocator is asked.
#[cfg(target_os = "linux")]
#[test]
fn the_heap_takes_memory_past_47_bits() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("library/high");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("high.c"), HIGH_PAGES).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/libmimalloc-sys/c_src/mimalloc/v3");
    let mut compile = common::command("cc");
    compile.args(["-O1", "-DMI_DEBUG=0", "high.c", "-o", "high", "-lpthread"]);
    let compiled = compile
        .arg("-I")
        .arg(source.join("include"))
        .arg("-I")
        .arg(source.join("src"))
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let run = common::command(dir.join("high")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "kept 1 found 1 gone 1\n".repeat(2));
}
