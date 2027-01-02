//! Tondo's own linker (H12): executables it links run, and `--strip`
//! leaves out their symbol table and nothing else.

#![cfg(target_os = "linux")]

mod common;

use object::{Object, ObjectSection, ObjectSymbol};
use std::path::Path;

fn build(dir: &Path, name: &str, strip: bool) -> Vec<u8> {
    let output = dir.join(name);
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    command.args(["build", "main.to", "--output"]).arg(&output).current_dir(dir);
    if strip {
        command.arg("--strip");
    }
    let status = command.status().unwrap();
    assert!(status.success());
    let run = common::command(&output).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "linked\n");
    std::fs::read(&output).unwrap()
}

#[test]
fn links_and_strips() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), "import std.console\n\nconsole.println(\"linked\")\n").unwrap();
    let full = build(&dir, "full", false);
    let stripped = build(&dir, "stripped", true);
    let file = object::File::parse(full.as_slice()).unwrap();
    assert!(file.symbols().any(|s| s.name() == Ok("tondo_main")));
    let unwinding = |file: &object::File| {
        [".eh_frame_hdr", ".eh_frame"].map(|name| file.section_by_name(name).unwrap().data().unwrap().to_vec())
    };
    let tables = unwinding(&file);
    let file = object::File::parse(stripped.as_slice()).unwrap();
    assert_eq!(file.symbols().count(), 0);
    // The report of a fault reads the tables, which stay.
    assert_eq!(unwinding(&file), tables);
    assert!(stripped.len() < full.len());
}

/// What the compiler and the linker make does not depend on how their work
/// spreads over the cores, which differs from one build to the next.
#[test]
fn builds_the_same_bytes_each_time() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link_same");
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\nimport std.json\nimport std.yaml\nimport std.regex\n\npub type Item = { name: String, tags: Array[String] }\n\nlet item = Item { name: \"x\", tags: [\"a\"] }\nlet text = json.encode(item)?\nlet _ = yaml.encode(item)\nlet _ = regex.Regex.compile(\"[a-z]+\")\nif text.length() > 0 {\n    console.println(\"linked\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let first = build(&dir, "first", false);
    let second = build(&dir, "second", false);
    assert!(first == second, "two builds of the same program differ");
}

/// A debug build has the DWARF gdb and lldb read: each function of the
/// program, and the line each run of its code comes from, one for each
/// statement, at the addresses its code has.
#[test]
fn debug_builds_have_their_lines_in_dwarf() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link-dwarf");
    std::fs::create_dir_all(&dir).unwrap();
    let program = "import std.console\n\nfn square(n: Int): Int {\n    let result = n * n\n    result\n}\n\n\
                   fn main() {\n    var total = 0\n    for i in 0..3 {\n        total += square(i)\n    }\n    \
                   console.println(\"total {total}\")\n}\n";
    std::fs::write(dir.join("app.to"), program).unwrap();
    let output = dir.join("app");
    let status = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "app.to", "--debug", "--output"])
        .arg(&output)
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = std::fs::read(&output).unwrap();
    let file = object::File::parse(bytes.as_slice()).unwrap();
    let section = |id: gimli::SectionId| -> Result<gimli::EndianSlice<'_, gimli::LittleEndian>, gimli::Error> {
        let data = file.section_by_name(id.name()).and_then(|s| s.data().ok()).unwrap_or(&[]);
        Ok(gimli::EndianSlice::new(data, gimli::LittleEndian))
    };
    let dwarf = gimli::Dwarf::load(section).unwrap();
    let mut units = dwarf.units();
    let header = units.next().unwrap().expect("a unit");
    let unit = dwarf.unit(header).unwrap();
    // The functions, by name and address.
    let mut functions = Vec::new();
    let mut entries = unit.entries();
    while let Some(entry) = entries.next_dfs().unwrap() {
        if entry.tag() == gimli::DW_TAG_subprogram {
            let name = entry.attr_value(gimli::DW_AT_name).unwrap();
            let name = dwarf.attr_string(&unit, name).unwrap().to_string_lossy().into_owned();
            let Some(gimli::AttributeValue::Addr(low)) = entry.attr_value(gimli::DW_AT_low_pc) else { panic!() };
            functions.push((name, low));
        }
    }
    let square = functions.iter().find(|(name, _)| name == "square").map(|&(_, low)| low).expect("square");
    let symbol = file.symbols().find(|s| s.name() == Ok("square")).map(|s| s.address());
    assert!(symbol.is_none_or(|address| address == square), "{functions:?}");
    // A row for each statement's line, the first of `square` at its start.
    let program = unit.line_program.clone().unwrap();
    let mut rows = program.rows();
    let mut lines = Vec::new();
    while let Some((_, row)) = rows.next_row().unwrap() {
        if !row.end_sequence() {
            lines.push((row.address(), row.line().map_or(0, |l| l.get())));
        }
    }
    for line in [4, 5, 9, 10, 11, 13] {
        assert!(lines.iter().any(|&(_, l)| l == line), "line {line}: {lines:?}");
    }
    assert!(lines.contains(&(square, 4)), "{lines:?}");
}

/// gdb stops a debug build at a line of its DWARF, and the `tondo` command
/// that `tondo dump plugin gdb` writes shows the stopped task's stack, from
/// a dump the program writes when gdb asks it to.
#[test]
fn gdb_stops_at_a_line_and_shows_the_tasks() {
    if common::command("gdb").arg("--version").output().is_err() {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link-gdb");
    std::fs::create_dir_all(&dir).unwrap();
    let program = "fn square(n: Int): Int {\n    let result = n * n\n    result\n}\n\nfn main() {\n    \
                   _ = square(3)\n    _ = square(4)\n}\n";
    std::fs::write(dir.join("app.to"), program).unwrap();
    let tondo = env!("CARGO_BIN_EXE_tondo");
    let status =
        common::command(tondo).args(["build", "app.to", "--debug", "--output", "app"]).current_dir(&dir).status();
    assert!(status.unwrap().success());
    let plugin = common::command(tondo).args(["dump", "plugin", "gdb"]).env("XDG_CACHE_HOME", &dir).output().unwrap();
    let load = String::from_utf8_lossy(&plugin.stdout).trim().to_string();
    assert!(load.starts_with("source "), "{load}");
    let ran = common::command("gdb")
        .args(["-q", "-batch", "-nx", "-ex", "set debuginfod enabled off", "-ex", &load])
        .args(["-ex", "break app.to:2", "-ex", "run", "-ex", "bt", "-ex", "tondo task 1", "-ex", "tondo locals"])
        .args(["-ex", "up", "-ex", "tondo print 3 * 2", "-ex", "tondo task 1", "app"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&ran.stdout);
    // An emulator does not let gdb trace a process.
    if shown.trim().is_empty() {
        return;
    }
    assert!(shown.contains("square () at app.to:2"), "{shown}");
    assert!(shown.contains("in main () at app.to:7"), "{shown}");
    assert!(
        shown.contains("task 1 (main) runs at app.to:2 in square") && shown.contains("app.to:7 in main"),
        "{shown}"
    );
    // The bindings of the frame gdb shows, as the debugger of Tondo shows them.
    assert!(shown.contains("n: Int = 3"), "{shown}");
    assert!(shown.contains("3 * 2 = 6"), "{shown}");
    // The frame above is at its call, and not at the line after it.
    assert!(shown.contains("task 1 (main) runs at app.to:7 in main"), "{shown}");
}

/// C that needs a function of its compiler's own library, as asking what the
/// processor has does on x86-64, is told the file that has it, and links with
/// it; a function of another library is told apart.
#[test]
fn a_function_of_libgcc_is_told_its_file() {
    let Ok(libgcc) = common::command("cc").arg("-print-libgcc-file-name").output() else { return };
    let libgcc = String::from_utf8_lossy(&libgcc.stdout).trim().to_string();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link-libgcc");
    std::fs::create_dir_all(&dir).unwrap();
    let code = "#if defined(__x86_64__)\nint needs(void) { __builtin_cpu_init(); return __builtin_cpu_supports(\"sse2\") != 0; }\n\
        #else\nint __aarch64_ldadd4_sync(int, int *);\nint needs(void) { int n = 1; return __aarch64_ldadd4_sync(2, &n); }\n#endif\n";
    std::fs::write(dir.join("needs.c"), code).unwrap();
    let program = "import std.console\nimport std.ffi\n\nextern fn needs(): ffi.CInt\nextern fn elsewhere()\n\n\
        fn main() {\n    console.println(\"{unsafe { needs() }}\")\n    // elsewhere\n}\n";
    std::fs::write(dir.join("app.to"), program).unwrap();
    std::fs::write(dir.join("both.to"), program.replace("// elsewhere", "unsafe { elsewhere() }")).unwrap();
    let make = |command: &str| {
        assert!(common::command("sh").args(["-c", command]).current_dir(&dir).status().unwrap().success())
    };
    make("cc -c -O1 needs.c -o needs.o && rm -f libneeds.a && ar rcs libneeds.a needs.o");
    let run = |args: &[&str]| {
        let ran =
            common::command(env!("CARGO_BIN_EXE_tondo")).arg("run").args(args).current_dir(&dir).output().unwrap();
        (String::from_utf8_lossy(&ran.stdout).into_owned(), String::from_utf8_lossy(&ran.stderr).into_owned())
    };
    let name = if cfg!(target_arch = "x86_64") { "`__cpu_model`" } else { "`__aarch64_ldadd4_sync`" };
    let advice = ", of the C compiler's own library: pass `--link \"$(cc -print-libgcc-file-name)\"`";
    let (_, said) = run(&["--link", "libneeds.a", "both.to"]);
    assert!(said.contains(&format!("{name}{advice}")), "{said}");
    assert!(said.contains("the C function `elsewhere`: add its library to"), "{said}");
    assert_eq!(run(&["--link", "libneeds.a", "--link", &libgcc, "app.to"]), ("1\n".into(), String::new()));
}

/// A shared library with a soname is found at run time only if the
/// external linker received its directory, including the comma, intact.
#[test]
fn a_native_search_path_keeps_its_comma() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link_comma");
    std::fs::create_dir_all(dir.join("native,libs")).unwrap();
    std::fs::write(dir.join("answer.c"), "int answer(void) { return 42; }\n").unwrap();
    let library = "native,libs/libtondo_answer.so";
    let made = common::command("cc")
        .args(["-shared", "-fPIC", "-Wl,-soname,libtondo_answer.so", "answer.c", "-o", library])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let program = "import std.console\nimport std.ffi\n\nextern fn answer(): ffi.CInt\n\n\
                   fn main() {\n    let value = unsafe { answer() }\n    console.println(\"{value}\")\n}\n";
    std::fs::write(dir.join("main.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", "main.to", "--link", library, "--output", "app"])
        .env("TONDO_CC", "cc")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = common::command(dir.join("app")).env_remove("LD_LIBRARY_PATH").output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    assert_eq!(ran.stdout, b"42\n");
}

/// A C library whose objects each add an entry to a section, as C code
/// registers what it has, and walks them from `__start_` to `__stop_` of
/// the section: the linker keeps the entries, though nothing names them,
/// together, between the two.
#[test]
fn sections_are_bounded_by_start_and_stop() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link_bounds");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let entry = "struct entry { const char *name; int value; };\n";
    let first = format!(
        "{entry}__attribute__((used, section(\"tondo_entries\"))) static const struct entry first = {{ \"first\", 1 }};\n\
         extern const struct entry __start_tondo_entries[], __stop_tondo_entries[];\n\
         int second_marker(void);\n\
         int entries_count(void) {{ return second_marker() + (int)(__stop_tondo_entries - __start_tondo_entries); }}\n\
         int entries_sum(void) {{\n    int sum = 0;\n    for (const struct entry *e = __start_tondo_entries; e < __stop_tondo_entries; e++) sum += e->value;\n    return sum;\n}}\n"
    );
    let second = format!(
        "{entry}static int unrelated = 7;\n\
         __attribute__((used, section(\"tondo_entries\"))) static const struct entry second = {{ \"second\", 41 }};\n\
         int second_marker(void) {{ return unrelated - 7; }}\n"
    );
    for (name, source) in [("first", first), ("second", second)] {
        std::fs::write(dir.join(format!("{name}.c")), source).unwrap();
        let compiled = common::command("cc")
            .args(["-c", "-fPIC", &format!("{name}.c"), "-o", &format!("{name}.o")])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    }
    let archived =
        common::command("ar").args(["rcs", "libentries.a", "first.o", "second.o"]).current_dir(&dir).status();
    assert!(archived.unwrap().success());
    let library = dir.join("libentries.a");
    let manifest = format!("[package]\nname = \"entries\"\n\n[native]\nlibraries = [\"{}\"]\n", library.display());
    std::fs::write(dir.join("tondo.toml"), manifest).unwrap();
    let program = "import std.console\nimport std.ffi\n\nextern fn entries_count(): ffi.CInt\nextern fn entries_sum(): ffi.CInt\n\n\
                   fn main() {\n    let (count, sum) = unsafe { (entries_count(), entries_sum()) }\n    console.println(\"{count} {sum}\")\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", ".", "--output", "entries"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run = common::command(dir.join("entries")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "2 42\n");
}

/// A C library may call `atexit`, which glibc's shared library leaves to
/// `libc_nonshared.a`, as it does to `pthread_atfork`.
#[test]
fn a_c_library_may_call_atexit() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link_atexit");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let source = "#include <stdio.h>\n#include <stdlib.h>\n\nstatic void bye(void) { puts(\"bye\"); }\n\n\
                  int farewell(void) { return atexit(bye); }\n";
    std::fs::write(dir.join("farewell.c"), source).unwrap();
    let compiled = common::command("cc")
        .args(["-c", "-fPIC", "farewell.c", "-o", "farewell.o"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let archived = common::command("ar").args(["rcs", "libfarewell.a", "farewell.o"]).current_dir(&dir).status();
    assert!(archived.unwrap().success());
    let library = dir.join("libfarewell.a");
    let manifest = format!("[package]\nname = \"farewell\"\n\n[native]\nlibraries = [\"{}\"]\n", library.display());
    std::fs::write(dir.join("tondo.toml"), manifest).unwrap();
    let program = "import std.console\nimport std.ffi\n\nextern fn farewell(): ffi.CInt\n\n\
                   fn main() {\n    let registered = unsafe { farewell() }\n    console.println(\"registered {registered}\")\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", ".", "--output", "farewell"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run = common::command(dir.join("farewell")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "registered 0\nbye\n");
}

/// A C library built for an executable reads libc's variables, as
/// `stdout`, directly: the executable holds a copy of each, which the
/// loader fills, and libc's own code reads the copy too.
#[test]
fn a_c_library_may_read_libc_variables() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link_copies");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let source = "#include <stdio.h>\n\nvoid greet(void) {\n    printf(\"to stdout\\n\");\n    fflush(stdout);\n    \
                  fputs(\"to stderr\\n\", stderr);\n}\n";
    std::fs::write(dir.join("greet.c"), source).unwrap();
    let compiled = common::command("cc").args(["-c", "greet.c", "-o", "greet.o"]).current_dir(&dir).output().unwrap();
    assert!(compiled.status.success(), "{}", String::from_utf8_lossy(&compiled.stderr));
    let archived = common::command("ar").args(["rcs", "libgreet.a", "greet.o"]).current_dir(&dir).status();
    assert!(archived.unwrap().success());
    let library = dir.join("libgreet.a");
    let manifest = format!("[package]\nname = \"greet\"\n\n[native]\nlibraries = [\"{}\"]\n", library.display());
    std::fs::write(dir.join("tondo.toml"), manifest).unwrap();
    let program = "import std.console\n\nextern fn greet()\n\n\
                   fn main() {\n    unsafe { greet() }\n    console.println(\"from Tondo\")\n}\n";
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let built = common::command(env!("CARGO_BIN_EXE_tondo"))
        .args(["build", ".", "--output", "greet"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let run = common::command(dir.join("greet")).output().unwrap();
    assert!(run.status.success(), "{:?}: {}", run.status, String::from_utf8_lossy(&run.stderr));
    assert_eq!(String::from_utf8_lossy(&run.stdout), "to stdout\nfrom Tondo\n");
    assert_eq!(String::from_utf8_lossy(&run.stderr), "to stderr\n");
}

/// Variables of libc's, and of a library of the test's own, that have several
/// names: C reads each by one, directly, and the library by another. Those of
/// the test's own are weak but for one, as libc's are: GNU's linker finds no
/// other names.
const ALIASES: &str = r#"#define _GNU_SOURCE
#include <errno.h>
#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

extern char **environ, **__environ;
extern int first, second;
extern const char *told[3];
extern long limit;
void library_sets(int value);
int library_reads(void);
int library_words(void);

void reads(void) {
    setenv("TZ", "EST5EDT,M3.2.0,M11.1.0", 1);
    tzset();
    volatile double below = -0.5;
    volatile double gamma = lgamma(below);
    (void)gamma;
    printf("one environ %d, set %d\n", &environ == &__environ, environ != NULL && environ[0] != NULL);
    printf("timezone %ld daylight %d tzname %s signgam %d\n", timezone, daylight, tzname[0], signgam);
    printf("program %d\n", strstr(program_invocation_name, "aliases") != NULL);
    printf("one of ours %d, starts as %d and %s", &first == &second, first, told[0] ? told[0] : "nothing");
    library_sets(5);
    printf(", set to %d %d", first, second);
    first = 7;
    printf(", and %d for the library, told %s\n", library_reads(), told[2]);
    printf("limit %ld after %d word\n", limit, library_words());
    fflush(stdout);
}
"#;

/// A later one, as `LATER` makes it, has only the names that C says. The mark
/// of a table's end, of no size, is where the next variable is.
const ALIASED: &str = r#"#ifdef LATER
int first = 1;
extern int second __attribute__((weak, alias("first")));
const char *told[3] = { "a", "b", "c" };
#else
int actual = 1;
extern int first __attribute__((weak, alias("actual")));
extern int second __attribute__((weak, alias("actual")));
const char *names[3] = { "a", "b", "c" };
extern const char *told[3] __attribute__((weak, alias("names")));
#define first actual
#define told names
#endif

__asm__(".pushsection .data\n.balign 8\n"
        ".globl words\n.type words, %object\n.size words, 8\nwords: .quad 1\n"
        ".globl words_end\n.type words_end, %object\n.size words_end, 0\nwords_end:\n"
        ".globl limit\n.type limit, %object\n.size limit, 8\nlimit: .quad 9\n"
        ".popsection\n");
extern long words[], words_end[];

void library_sets(int value) {
    first = value;
    told[2] = "it";
}

int library_reads(void) {
    return first;
}

int library_words(void) {
    return words_end - words;
}
"#;

/// A shared library's variable that has several names is one in the program
/// too, whichever of them the C that reads it directly says: with a copy of
/// `environ` alone, libc went on with its own `__environ`, and the program had
/// no environment nor gave its children one. By the system's linker too.
#[test]
fn a_copied_variable_has_all_its_names() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("link_aliases");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("reads.c"), ALIASES).unwrap();
    std::fs::write(dir.join("aliased.c"), ALIASED).unwrap();
    let manifest = format!(
        "[package]\nname = \"aliases\"\n\n[native]\nlibraries = [\"{0}/libreads.a\", \"{0}/libaliased.so\", \"m\"]\n",
        dir.display()
    );
    std::fs::write(dir.join("tondo.toml"), manifest).unwrap();
    let program = r#"import std.console
import std.env
import std.process

extern fn reads()

fn main() {
    unsafe { reads() }
    console.println("Tondo has {env.get("OF_THE_TEST") ?? "none"}")
    _ = process.command("sh", "-c", "echo its child has $OF_THE_TEST").run()
}
"#;
    std::fs::write(dir.join("src/main.to"), program).unwrap();
    let make = |arguments: &[&str]| {
        let made = common::command(arguments[0]).args(&arguments[1..]).current_dir(&dir).output().unwrap();
        assert!(made.status.success(), "{arguments:?}: {}", String::from_utf8_lossy(&made.stderr));
    };
    for system in [false, true] {
        // C for an executable reaches a variable directly; on arm64 only that
        // of one with a fixed address does, which GNU's linker takes in no other.
        let direct = if cfg!(target_arch = "aarch64") && !system { "-fno-pie" } else { "-fpie" };
        make(&["cc", "-O1", direct, "-c", "reads.c", "-o", "reads.o"]);
        make(&["ar", "rcs", "libreads.a", "reads.o"]);
        make(&["cc", "-O1", "-shared", "-fPIC", "aliased.c", "-o", "libaliased.so"]);
        let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
        let _ = std::fs::remove_file(dir.join("aliases"));
        build.args(["build", ".", "--output", "aliases"]).current_dir(&dir);
        if system {
            build.env("TONDO_CC", "cc");
        }
        let built = build.output().unwrap();
        assert!(built.status.success(), "by cc {system}: {}", String::from_utf8_lossy(&built.stderr));
        for later in [false, true] {
            if later && system {
                // GNU's makes the copy by the library's own name, and the
                // program does not start without it.
                continue;
            }
            if later {
                make(&["cc", "-O1", "-shared", "-fPIC", "-DLATER", "aliased.c", "-o", "libaliased.so"]);
            }
            let run = common::command(dir.join("aliases")).env("OF_THE_TEST", "it").output().unwrap();
            let expected = "one environ 1, set 1\n\
                            timezone 18000 daylight 1 tzname EST signgam -1\n\
                            program 1\n\
                            one of ours 1, starts as 1 and a, set to 5 5, and 7 for the library, told it\n\
                            limit 9 after 1 word\n\
                            Tondo has it\n\
                            its child has it\n";
            assert_eq!(
                String::from_utf8_lossy(&run.stdout),
                expected,
                "by cc {system}, a later library {later}: {:?} {}",
                run.status,
                String::from_utf8_lossy(&run.stderr)
            );
        }
    }
}
