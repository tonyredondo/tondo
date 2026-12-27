#!/bin/sh
# What tests.sh's watchdog asks of macOS, which has no /proc and no setsid.
#
#   standing.sh run <command>...   the command, in a session of its own
#   standing.sh says <pid>         where each process that descends from it, or
#                                  is of its group, stands: the stacks of its
#                                  threads, which Rust's tests name, and its
#                                  open files
set -u
case $1 in
    run)
        shift
        exec perl -MPOSIX=setsid -e 'setsid(); exec { $ARGV[0] } @ARGV; die "$ARGV[0]: $!\n"' "$@"
        ;;
    says) root=$2 ;;
    *) echo "standing.sh: run or says, not $1" >&2; exit 1 ;;
esac
# A tool that stands too, at a process the kernel holds, is ended.
bounded() {
    "$@" 2>&1 &
    tool=$!
    (sleep 30 && $as kill -KILL "$tool") > /dev/null 2>&1 &
    cap=$!
    wait "$tool" 2> /dev/null
    kill "$cap" 2> /dev/null
}
# Another process's stacks are read by root where it may be asked.
as=
sudo -n true 2> /dev/null && as="sudo -n"
family=$(ps -axo pid=,ppid=,pgid= | awk -v root="$root" '
    { parent[$1] = $2; if ($1 == root || $3 == root) of[$1] = 1 }
    END {
        do { grew = 0; for (one in parent) if (!(one in of) && (parent[one] in of)) of[one] = grew = 1 } while (grew)
        for (one in of) print one
    }' | sort -n)
ps -o pid,ppid,pgid,stat,rss,etime,time,command -p "$(echo $family | tr ' ' ',')" | cut -c1-300
for one in $family; do
    # One that ended meanwhile, as the tools that listed them did.
    command=$(ps -o command= -p "$one" | cut -c1-300)
    [ -n "$command" ] || continue
    echo "process $one: $command"
    bounded $as sample "$one" 1 -mayDie -file /dev/stdout | sed -n '/^Call graph/,/^Total number/p' | cut -c1-200
    bounded $as lsof -n -P -p "$one" | awk '{ print "  fd " $4 " " $5 " " $9 " " $10 }'
done
