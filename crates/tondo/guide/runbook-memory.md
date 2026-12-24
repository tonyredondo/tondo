# Runbook: memory that grows

A program that keeps growing keeps what it should let go. Dumps taken over time
say what grows and from which line: `TONDO_DUMP_WHEN` takes them by itself.

```tondo file=keeps.to
import std.console
import std.time

fn remember(seen: var Array[String], round: Int) {
    for at in 0..400 {
        seen.push("request {round} {at}, with what a cache that never lets go holds")
    }
}

fn main() {
    var seen: Array[String] = []
    for round in 0..6000 {
        remember(var seen, round)
        time.sleep(time.milliseconds(10))
    }
    console.println("{seen.length()}")
}
```

```sh
tondo build keeps.to --output keeps
mkdir dumps
TONDO_HEAP_RATE=16384 TONDO_DUMP=dumps TONDO_DUMP_WHEN=every=200ms,keep=100 ./keeps &
while kill -0 $! && [ "$(ls dumps | wc -l)" -lt 4 ]; do sleep 0.1; done
kill $!
```

A trend takes three dumps of a program that runs, and the first may come before
`main` starts: let it run until there are four.

The places come from samples, one in every 512 KiB, so growth of less than a
few megabytes may show at no place; with less than four samples' worth, the
trend says so (`few_samples`). This program grows by one or two megabytes in
that time: `TONDO_HEAP_RATE=16384` samples it every 16 KiB. A service that dumps
every few minutes does without it.

`dump_trend` compares them: what keeps growing, by the line that made it, how
fast, and which requests grow slower and where tasks pile up. `held` is the
heap's level and `regions` that of the regions, where a release build puts what
goes when a scope ends: a leak in a scope that never ends grows there.

```mcp
dump_trend {"dir": "dumps"}
=> keeps.to:6
```

`dump_diff` compares two dumps, by place, and `dump_read` with `heap` says what
one holds. In a debugger, `retainers <path>` says what keeps a value alive.

Line 6 is the array that only grows: keep what is needed, or a fixed number of
the last ones, and the trend goes flat. Memory that does not grow, but is
allocated and let go too often: `runbook-allocations`.
