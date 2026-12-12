#!/bin/bash
# The library of `a_body_read_from_a_thread_of_the_host_lets_the_library_unload`
# (crates/tondo/tests/library.rs) as the tree $1 builds it, its host run $3
# times plain and $3 times with shim.so preloaded, which names the stack of
# each destructor of a thread-local the library registers on any thread,
# what keeps it loaded on glibc while that thread lives, and the threads
# alive at each dlclose. Then the test itself. $2 labels the side.
set -u
TREE=$1 SIDE=$2 TIMES=$3 HERE=$(cd "$(dirname "$0")" && pwd)
W=$RUNNER_TEMP/$SIDE; mkdir -p "$W/bodies/src"
cd "$TREE" || exit 1
echo "== $SIDE: $(git log --oneline -1), tree $(git add -A && git write-tree)"
cargo build -q --locked -p tondo || exit 1
python3 - "$W" <<'PY'
import re, sys
w = sys.argv[1]
s = open("crates/tondo/tests/library.rs").read()
open(w + "/bodies/src/bodies.to", "w").write(re.search(r'const BODIES: &str = r#"(.*?)"#;', s, re.S).group(1))
open(w + "/host.c", "w").write(re.search(r'const BODIES_HOST: &str = r#"(.*?)"#;', s, re.S).group(1))
PY
(cd "$W/bodies" && "$TREE/target/debug/tondo" build --library --output out > /dev/null) || exit 1
gcc "$W/host.c" -o "$W/host" -ldl && gcc -shared -fPIC -O1 -o "$W/shim.so" "$HERE/shim.c" -ldl || exit 1
so=$W/bodies/out/libbodies.so
echo "flags: $(readelf -d "$so" | grep -E 'FLAGS' | tr -s ' ' | tr '\n' ';')"
echo "unique symbols: $(readelf --dyn-syms "$so" | grep -c UNIQUE)"
# Plain and with the shim, then both again beside busy loops on every
# processor twice over, as the job's other tests load the runner.
busy() { for c in $(seq $(( $(nproc) * 2 ))); do (while :; do :; done) & done; }
for mode in plain shim loaded-plain loaded-shim; do
  case $mode in loaded-plain) busy;; esac
  loaded=0
  for i in $(seq "$TIMES"); do
    case $mode in *shim) pre=$W/shim.so;; *) pre=;; esac
    SHIM_MATCH=libbodies LD_PRELOAD=$pre TONDO_WORKERS=2 timeout 60 "$W/host" "$so" > "$W/out.$mode.$i" 2> "$W/err.$mode.$i"
    loaded=$((loaded + $(grep -c '^loaded' "$W/out.$mode.$i")))
  done
  echo "$mode: $TIMES runs, $loaded of $((TIMES * 3)) closes left the library loaded"
done
# The whole test binary of the libraries, its tests side by side, as the job runs it.
red=0
for i in $(seq 10); do
  cargo test -q --locked -p tondo --test library > "$W/whole.$i.txt" 2>&1 || red=$((red + 1))
done
echo "the libraries' tests, 10 times beside the busy loops: $red red"
grep -h -E '^  left' "$W"/whole.*.txt | sort | uniq -c
kill $(jobs -p) 2>/dev/null
# Each distinct stack the shim saw, its frames in the library named.
python3 - "$so" "$W"/err.*shim.* <<'PY2'
import collections, re, subprocess, sys
so, files = sys.argv[1], sys.argv[2:]
stacks, current = collections.Counter(), None
for name in files:
    for line in open(name, errors="replace"):
        if line.startswith("shim: thread-local"):
            if current: stacks[tuple(current)] += 1
            current = [re.sub(r"thread \d+", "thread N", line.rstrip())]
        elif line.startswith("shim:   ") and current is not None:
            current.append(line.rstrip())
    if current: stacks[tuple(current)] += 1
    current = None
print(f"registrations seen: {sum(stacks.values())}")
# Each close the shim saw, by whether it left the library loaded and by the
# threads then alive, their numbers taken out.
closes = collections.Counter(
    re.sub(r" \d+:", " ", l.rstrip()) for name in files for l in open(name, errors="replace") if l.startswith("shim: dlclose"))
for line, count in sorted(closes.items()):
    print(f"{count} times: {line}")
# Where each thread alive at a close that left the library loaded was made.
import functools
@functools.lru_cache(maxsize=None)
def symbol(address):
    return subprocess.run(["addr2line", "-f", "-C", "-e", so, address], capture_output=True, text=True).stdout.split("\n")[0]
def named(line):
    m = re.search(r"libbodies\.so\+(0x[0-9a-f]+)", line)
    return line + "  = " + symbol(m.group(1)) if m else line
makers = collections.Counter()
for name in files:
    lines = [l.rstrip() for l in open(name, errors="replace")]
    for at, l in enumerate(lines):
        if l.startswith("shim: dlclose left it loaded") and int(re.search(r"with (\d+) threads", l).group(1)) > 1:
            stack, i = [], at + 1
            while i < len(lines) and (lines[i].startswith("shim: thread ") and "made at" in lines[i] or lines[i].startswith("shim:   ")):
                stack.append(re.sub(r"thread \d+", "thread N", lines[i]))
                i += 1
            makers[tuple(stack)] += 1
# Who asked for each runtime of HTTP built: the stacks that made a thread
# in http::runtime, grouped, each kind named once.
built = collections.Counter()
for name in files:
    lines = [l.rstrip() for l in open(name, errors="replace")]
    for at, l in enumerate(lines):
        if l == "shim: made a thread at:":
            stack, i = [], at + 1
            while i < len(lines) and lines[i].startswith("shim:   "):
                stack.append(lines[i])
                i += 1
            built[tuple(stack)] += 1
kinds = {stack: [named(line) for line in stack] for stack in built}
asked = collections.Counter()
for stack, count in built.items():
    if any("http::runtime" in line and "closure" not in line for line in kinds[stack]):
        asked[tuple(kinds[stack])] += count
print(f"threads made: {sum(built.values())}; runtimes of HTTP asked for by:")
for stack, count in asked.most_common(8):
    print(f"{count} times:")
    for line in stack:
        print(line)
for stack, count in makers.most_common(4):
    print(f"{count} closes that left it loaded had these threads alive:")
    for line in stack:
        print(named(line))
for stack, count in stacks.most_common(5):
    print(f"{count} times:")
    for line in stack:
        m = re.search(r"libbodies\.so\+(0x[0-9a-f]+)", line)
        if m:
            named = subprocess.run(["addr2line", "-f", "-C", "-e", so, m.group(1)], capture_output=True, text=True).stdout.split("\n")[0]
            line += "  = " + named
        print(line)
PY2
cargo test -q --locked -p tondo --test library -- --exact a_body_read_from_a_thread_of_the_host_lets_the_library_unload > "$W/test.txt" 2>&1
echo "the test: $?"; grep -E '^  left|^ right|test result' "$W/test.txt"
