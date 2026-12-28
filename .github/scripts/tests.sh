#!/bin/sh
# Runs what `cargo test --workspace` runs, its test binaries two at a time
# instead of one after another: tests.sh [<at once> [<part>]]. Each runs from
# its package's directory, as cargo runs it, the longest first; each says when
# it starts, so that one that hangs shows, and its output comes whole once
# it ends. A binary is one process, as under cargo, which the tests that
# take ports and directories by process rely on, but the cases': theirs is
# two, each with half of the cases (`TONDO_CASES_SHARD`), in a directory of
# its own and under a watch of its own.
#
# On a slow runner two jobs share them: the part 1/2 runs the binaries that
# `first` names, and 2/2 every other, whatever it is, so that a new one runs
# in one of them without being named here, and none in both.
set -u
at_once=${1:-2} part=${2:-}
first="cases examples simd"
case $part in
    '' | 1/2 | 2/2) ;;
    *)
        echo "tests.sh: the part is 1/2 or 2/2, or none for every test, not $part" >&2
        exit 1
        ;;
esac
if [ -n "${TONDO_CASES_SHARD:-}" ]; then
    echo "tests.sh shares the cases out by itself: run it without TONDO_CASES_SHARD=$TONDO_CASES_SHARD," \
        "or that share alone with cargo test --workspace --test cases" >&2
    exit 1
fi
# The tests of the cases' binary that share out what they run: the first
# half's process runs every test, the second one these alone. `workflows.rs`
# holds the list to the tests that do.
shared="cases projects vectors_at_the_level_of_avx2"
# The disk left where the tests write, as this starts and as it ends however
# it does: how far a run is from filling it. The tests' scratch stays until
# the end, so the last figure is about the least there was.
disk_left() {
    echo "disk as tests.sh $1:"
    df -h . "${TMPDIR:-/tmp}"
}
disk_left starts
trap 'disk_left ends' EXIT
work=$(mktemp -d)
cargo test --workspace --no-run --message-format=json-render-diagnostics > "$work/built" || exit 1
jq -r 'select(.profile.test == true and .executable != null)
    | (.manifest_path | rtrimstr("Cargo.toml")) + " " + .executable' "$work/built" > "$work/all" || exit 1
# Each line is the share it runs, or whole, its directory and the binary.
# The longest of x86's: the cases, then the tests of `tondo test` and of
# the tools that observe a program.
{
    for half in 1/2 2/2; do grep -E '/cases-[0-9a-f]+$' "$work/all" | sed "s|^|$half |"; done
    grep -E '/(testing|observe)-[0-9a-f]+$' "$work/all" | sed 's/^/whole /'
    grep -vE '/(cases|testing|observe)-[0-9a-f]+$' "$work/all" | sed 's/^/whole /'
} > "$work/every"
named="/($(echo "$first" | tr ' ' '|'))-[0-9a-f]+\$"
case $part in
    1/2) grep -E "$named" "$work/every" ;;
    2/2) grep -vE "$named" "$work/every" ;;
    *) cat "$work/every" ;;
esac > "$work/order"
# The name a line of these goes by: the binary's, and which half.
name_of() {
    case ${1%% *} in
        whole) basename "${1##* }" ;;
        *) echo "$(basename "${1##* }")-$(echo "${1%% *}" | sed 's|/|of|')" ;;
    esac
}
# The command that runs alone what a line of these ran.
alone() {
    case ${1%% *} in
        1/2) echo "TONDO_CASES_SHARD=1/2 cargo test --workspace --test cases" ;;
        2/2) echo "TONDO_CASES_SHARD=2/2 cargo test --workspace --test cases -- --exact $shared" ;;
    esac
}
# How long a binary may run, in seconds. A test that hangs ends by a limit
# of its own, so this only catches a binary that stands as a whole, and it
# is half as much again as the longest take on a slow runner. The musl job
# of x86-64, in four runs of December 2026: the cases, one process then,
# took 1,284, 1,603, 1,549 and over 1,800 s, where the bound was 1,800 and
# cut them while they still built one case after another, and the tests of
# `tondo test` 1,620, 1,626, 1,362 and 1,762. One runner is that much slower
# than another: in two runs of one day the tests of `tondo test` took 1,032
# and 1,704 s, and the cases, still one process, 1,689 s and then over 2,700,
# which cut them near their end with nothing hung. They grow with the suite
# too, so one that passes two thirds of it is a warning of the run: the time
# to split it, before it is red. A job that runs this has a timeout-minutes
# that leaves the last binary to start its whole bound, or the watchdog
# could not say what hung. TESTS_CAP sets another, to try the watchdog.
cap=${TESTS_CAP:-2700}
# A watchdog ends a binary, in a process group of its own, that runs past
# that bound or, on Linux, holds past its share of the machine's memory,
# with what each of its processes held, where its threads were then and,
# for one that ran too long, a minute before, and a QUIT first, at which a
# Tondo program says where each task is: a runaway test then fails with its
# log, where otherwise it took the runner down with it, log and all. On
# macOS standing.sh says where they stand.
share='' watched=''
here=$(cd "$(dirname "$0")" && pwd)
if [ -r /proc/meminfo ] && command -v setsid > /dev/null; then
    watched=linux
    share=$(awk -v at_once="$at_once" '/MemTotal/ { print int($2 * 0.6 / at_once) }' /proc/meminfo)
elif [ "$(uname)" = Darwin ]; then
    watched=macos
fi
export work share cap shared watched here
while read -r line; do printf '%s %s\0' "$(name_of "$line")" "$line"; done < "$work/order" |
    xargs -0 -n 1 -P "$at_once" sh -c '
    name=${1%% *} line=${1#* }
    half=${line%% *} line=${line#* }
    dir=${line% *} test=${line##* }
    set --
    if [ "$half" != whole ]; then
        export TONDO_CASES_SHARD="$half"
        # The names of tests, one word each.
        [ "$half" = 1/2 ] || set -- --exact $shared
    fi
    echo "started $name"
    start=$(date +%s)
    if [ -n "$watched" ]; then
        case $watched in
            linux) (cd "$dir" && exec setsid "$test" "$@") >> "$work/$name.log" 2>&1 & ;;
            macos) (cd "$dir" && exec sh "$here/standing.sh" run "$test" "$@") >> "$work/$name.log" 2>&1 & ;;
        esac
        pid=$!
        page=$(($(getconf PAGESIZE) / 1024))
        # The processes of its group: the id, parent, state and KiB held of
        # each, and with "all", what it waits for in the kernel and its
        # command. From /proc, as BusyBox ps selects no group, and with no
        # process of its own for each one.
        group() {
            all=${1:-}
            for proc in /proc/[0-9]*; do
                read -r line 2> /dev/null < "$proc/stat" || continue
                set -- ${line##*) }
                [ "$3" = "$pid" ] || continue
                state=$1 parent=$2
                read -r _ pages _ 2> /dev/null < "$proc/statm" || continue
                if [ -n "$all" ]; then
                    # It has no newline, which read takes as a failure.
                    wchan=
                    read -r wchan 2> /dev/null < "$proc/wchan"
                    echo "${proc#/proc/} $parent $state $((pages * page)) ${wchan:-?} $(tr "\0" " " < "$proc/cmdline" 2> /dev/null)"
                else
                    echo "$((pages * page))"
                fi
            done
        }
        # Every process that descends from the binary, or is of its group,
        # and how long it has run, with its threads: the call each is in and
        # what it waits for in the kernel, its state, the processor time it
        # took in user and in system code, in ticks, and how often it
        # switched; then the open files and the locks of the system. A hang
        # is read from this, where a stack alone says little: which build
        # waits, on what, and who holds it. The watchdog takes it a minute
        # before it ends a binary and again as it ends it: a thread that
        # stopped is the same in both, one that loops took user time between
        # them, and one slowed in the kernel took system time, switched, and
        # called with other arguments.
        tick=$(getconf CLK_TCK)
        threads() {
            family=" $pid " grew=1
            while [ -n "$grew" ]; do
                grew=
                for proc in /proc/[0-9]*; do
                    read -r line 2> /dev/null < "$proc/stat" || continue
                    set -- ${line##*) }
                    case "$family" in *" ${proc#/proc/} "*) continue ;; esac
                    case "$family" in *" $2 "*) ;; *) [ "$3" = "$pid" ] || continue ;; esac
                    family="$family${proc#/proc/} " grew=1
                done
            done
            read -r up _ < /proc/uptime
            for proc in $family; do
                set -- ?
                read -r line 2> /dev/null < "/proc/$proc/stat" && set -- ${line##*) }
                age=$((${up%.*} - ${20:-0} / tick))
                echo "process $proc, $age s old: $(tr "\0" " " < "/proc/$proc/cmdline" 2> /dev/null | cut -c1-300)"
                for thread in /proc/"$proc"/task/*; do
                    comm= wchan= call=
                    read -r comm 2> /dev/null < "$thread/comm"
                    read -r wchan 2> /dev/null < "$thread/wchan"
                    read -r call 2> /dev/null < "$thread/syscall"
                    set -- ?
                    read -r line 2> /dev/null < "$thread/stat" && set -- ${line##*) }
                    switches=
                    while read -r key count; do
                        case $key in *ctxt_switches:) switches="$switches $count" ;; esac
                    done 2> /dev/null < "$thread/status"
                    echo "  thread ${thread##*/} $comm: waits in ${wchan:-?}, call ${call:-?}, state $1," \
                        "user ${12:-?} system ${13:-?} in 1/$tick s, switches${switches:- ?}"
                done
                for fd in /proc/"$proc"/fd/*; do
                    echo "  fd ${fd##*/}: $(readlink "$fd" 2> /dev/null)"
                done
            done
            echo "locks:"
            cat /proc/locks 2> /dev/null
        }
        if [ "$watched" = macos ]; then
            group() { :; }
            threads() { sh "$here/standing.sh" says "$pid"; }
        fi
        early= past=
        while kill -0 "$pid" 2> /dev/null; do
            held=0
            for kib in $(group); do held=$((held + kib)); done
            ran=$(($(date +%s) - start))
            if [ "$ran" -gt $((cap - 60)) ] && [ -z "$early" ]; then
                early=1
                {
                    echo "watchdog: $name has run $ran s, a minute short of $cap s; its threads now, to set beside those at $cap s:"
                    threads
                } >> "$work/$name.log" 2>&1
            fi
            if [ "$held" -gt "${share:-$held}" ] || [ "$ran" -gt "$cap" ]; then
                {
                    echo "watchdog: $name ${share:+holds $held KiB }after $ran s, past ${share:+$share KiB or }$cap s:"
                    [ -z "$share" ] || echo "pid parent state KiB wchan command"
                    group all
                    threads
                } >> "$work/$name.log" 2>&1
                # With no "--", which dash takes for a process, and then
                # signals none.
                past=1
                kill -QUIT "-$pid" 2> /dev/null
                # The list of a Tondo program takes some five seconds where a
                # thread does not answer, and nine with 20,000 tasks beside it.
                waited=0
                while [ "$waited" -lt 20 ] && kill -0 "-$pid" 2> /dev/null; do
                    sleep 1
                    waited=$((waited + 1))
                done
                kill -KILL "-$pid" 2> /dev/null
                break
            fi
            sleep 1
        done
        wait "$pid"
    else
        (cd "$dir" && "$test" "$@") > "$work/$name.log" 2>&1
    fi
    code=$?
    # It hung, though what QUIT ended may have let it go on to a good end.
    [ -z "${past:-}" ] || [ "$code" != 0 ] || code=137
    echo $code > "$work/$name.code"
    ran=$(($(date +%s) - start))
    until mkdir "$work/lock" 2>/dev/null; do sleep 1; done
    if [ -n "$watched" ] && [ "$ran" -gt $((cap * 2 / 3)) ]; then
        echo "::warning::$name ran $ran s, past two thirds of the $cap s at which tests.sh ends it"
    fi
    echo "::group::$name: exit $code in $ran s"
    cat "$work/$name.log"
    echo "::endgroup::"
    rmdir "$work/lock"
' tests
status=0
while read -r line; do
    name=$(name_of "$line")
    code=$(cat "$work/$name.code" 2>/dev/null || echo missing)
    if [ "$code" != 0 ]; then
        echo "failed: $name ($code)"
        again=$(alone "$line")
        [ -z "$again" ] || echo "that half alone: $again"
        grep -E '^test .* FAILED$|panicked at' "$work/$name.log" | head -20
        status=1
    fi
done < "$work/order"
# The documentation's examples, none today, as cargo would run them.
[ "$part" = 1/2 ] || cargo test --workspace --doc || status=1
rm -rf "$work"
exit $status
