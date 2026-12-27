#!/bin/sh
# Runs, under qemu's emulation, the tests built for another architecture
# that target/emulated lists, each from its package's directory as cargo
# runs it. The cases linked statically and as debug builds run natively,
# in the jobs of each architecture. The tests run as `$OWNER` (uid:gid),
# the owner of the checkout, with what they use installed: a C compiler,
# git, curl and kill.
#
# With `TONDO_CASES_SHARD=k/n`, as jobs share them out, it runs the k-th of
# n shares: the binary of the cases, which takes that share of them by the
# same variable, and of the other binaries every n-th of the list, so that
# the same list puts each in the same share. A line of the list may say
# `k/n` after its binary, for that part alone of the binary's tests.
export DEBIAN_FRONTEND=noninteractive
# Who owns each value (`owns.rs`) is judged where the tests run natively: the
# MIR is the same here, and judging it under qemu takes many times as long.
export TONDO_OWNS=off
apt-get update -qq && apt-get install -y -qq gcc git curl procps > /dev/null || exit 1
awk -v share="$TONDO_CASES_SHARD" '
  BEGIN { of = split(share, part, "/") == 2 ? part[2] : 1 }
  $2 ~ /\/cases-[0-9a-f]+$/ || of == 1 || others++ % of == part[1] - 1
' target/emulated > /tmp/share
[ -s /tmp/share ] || { echo "no tests to run: target/emulated has none for the share \"$TONDO_CASES_SHARD\""; exit 1; }
exec setpriv --reuid="${OWNER%:*}" --regid="${OWNER#*:}" --clear-groups env HOME=/tmp sh -c '
# A process and every process under it.
tree() {
  echo "$1"
  for child in $(ps -o pid= --ppid "$1" 2>/dev/null); do
    tree "$child"
  done
}
# The CPU time of a process and of every process under it, user and system,
# with what the children it collected gave it (utime, stime, cutime,
# cstime). Any change is life, a fall too, as a child that ends takes its
# own away until its parent collects it; a deadlock of qemu, every thread in
# a futex of its data, spends none.
cpu() {
  total=0
  for p in $(tree "$1"); do
    stat=$(cat "/proc/$p/stat" 2>/dev/null) || continue
    set -- ${stat##*") "}
    total=$((total + ${12} + ${13} + ${14} + ${15}))
  done
  echo $total
}
# What a test binary was doing when it is stopped: the system call each of
# its threads waits in, read by this shell, its parent, as ptrace allows,
# and the processes, as it often waits on one it started.
said() {
  echo "$2"
  for thread in /proc/$1/task/*; do
    read -r name < "$thread/comm"
    read -r call < "$thread/syscall"
    echo "  $name: $call"
  done
  ps -eo pid,ppid,etimes,stat,wchan:20,args | cut -c1-200
}
# A test binary that spends no CPU for ten minutes has hung: it fails, with
# what it was doing. Slow is not hung: the cases under emulation build for
# minutes at a time, and their count grows. When the job is about to reach
# its limit, `$EMULATED_DEADLINE` (seconds since the epoch), whatever runs
# says so in the same way and the run ends red, rather than be cut with
# nothing said.
run() {
  "$@" &
  pid=$! began=$(date +%s) quiet=0
  last=$(cpu $pid)
  while kill -0 $pid 2>/dev/null; do
    now=$(date +%s)
    if [ -n "$EMULATED_DEADLINE" ] && [ "$now" -ge "$EMULATED_DEADLINE" ]; then
      said $pid "the job ends: $1 ran $(( (now - began) / 60 )) min"
      kill -9 $(tree $pid)
      return 3
    fi
    sleep 10
    spent=$(cpu $pid)
    if [ "$spent" = "$last" ]; then
      quiet=$((quiet + 10))
    else
      quiet=0 last=$spent
    fi
    if [ $quiet -ge 600 ]; then
      said $pid "hung: $1 spent no CPU in ten minutes, $(( (now - began) / 60 )) min after it started"
      # With what it started, which would run beside the second try.
      kill -9 $(tree $pid)
      return 2
    fi
  done
  wait $pid
}
# The names of the tests of a binary that are in its part `k/n`, every n-th.
names() {
  "$1" --list --format terse | sed -n "s/: test$//p" | awk "NR % ${2#*/} == ${2%/*} - 1"
}
status=0 ended=""
while read -r dir test part; do
  if [ -n "$ended" ]; then
    echo "not run: $test $part"
    continue
  fi
  echo "== $test $part from $dir, $(date -u +%H:%M:%S)"
  set -- "$test"
  if [ -n "$part" ]; then
    set -- "$test" --exact $(cd "$dir" && names "$test" "$part")
    [ $# -gt 2 ] || { echo "no tests in the part $part of $test"; status=1; continue; }
  fi
  (cd "$dir" && run "$@")
  code=$?
  # qemu 11 can deadlock in its own locks among threads that start processes:
  # every thread in a futex of its data, and children no one collects. A
  # hang of the tests hangs again; what the first one said stays in the log.
  if [ $code = 2 ]; then
    echo "hung once, which qemu does by itself: once more"
    (cd "$dir" && run "$@")
    code=$?
  fi
  # What the end of the job leaves out is said, not run.
  [ $code != 3 ] || ended=yes
  [ $code = 0 ] || status=1
done < /tmp/share
exit $status
'
