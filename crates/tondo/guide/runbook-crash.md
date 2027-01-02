# Runbook: a crash

A program ended with a panic or a crash, here or somewhere else. The goal is
the line that failed and the values that made it fail, before changing code.

If the stack ends in `tondo_plugin_contract`, rebuild the plugin library
with the current `tondo build --library`. The library catches a panic in
`@plugin.Export` and the current loader reports its message as
`plugin.Error.NotLoaded`. Check the initialization in that function.

## With the program at hand

```tondo file=orders.to
import std.console

type Order = { id: Int, lines: Array[Int] }

fn total(order: Order): Int {
    var sum = 0
    for at in 0..order.lines.length() + 1 {
        sum += order.lines[at]
    }
    sum
}

fn main() {
    let order = Order { id: 7, lines: [10, 20] }
    console.println("{total(order)}")
}
```

`run` says all a panic knows: its code, its words and where each call was.
Often that is the whole answer, and nothing else is needed. The program also
left a dump, with what each task held, which `dump_read` reads (below).

```mcp
run {"path": "orders.to"}
=> panic[P0001]: bounds: index 2 is out of bounds
=> orders.to:8:16
=> a dump of the program is in
=> next: `dump_read` reads the dump it left
```

`explain` says what a code means and what usually causes it.

```mcp
explain {"code": "P0001"}
=> An index or bound outside the range allowed
```

## With a dump

A program that panics, faults or deadlocks leaves a dump, with the values each
task held when it ended, and its last line of error output says where: in
`~/.cache/tondo/dumps`, the latest 20, or where `TONDO_DUMP` says, as here, to
keep them together. Of a program that ran elsewhere, the dump is all there is.

```sh
tondo build orders.to --output orders
mkdir dumps
TONDO_DUMP=dumps ./orders
```

`dump_group` comes first with a directory: it sorts the dumps by failure, the
most frequent first, so that you work on what matters and on each one once.

```mcp
dump_group {"dir": "dumps"}
=> orders.to:8 in total
```

`dump_read` with `why` says what stands out; `locals` gives the values of the
frame that failed, which is what `run` cannot show.

```mcp
dump_read {"file": "<dump>", "view": "why"}
=> index 2 is out of bounds
dump_read {"file": "<dump>", "view": "locals"}
=> .lines
```

The index is 2 and `lines` has two values: the loop goes one too far.

What a dump holds depends on the build. One made with `debug` keeps every
value of every frame. A release build keeps none on purpose, and its dump has
what was still in place where the task stopped: at a check that failed, of
bounds, of an overflow or of a division by zero, the values the function's
code still held. When the binding wanted is not there, build with `debug` and
run it again, or go back from a recording: `runbook-once`.

## A crash in the runtime

A crash whose report ends `tondo runtime: the fault is in` functions of the
runtime, or one inside the allocator, often as the program ends and once in
many runs, is a bug of tondo's or of C code the program calls, and most often
memory written after it was freed. Run it again with `TONDO_HEAP_CHECK=1` in
its environment, or the tests with `tondo test --heap-check`: a block freed is
unreadable then, and the first touch of one ends the program at once, in every
run that makes it, with the stack that touched it and, under `freed at`, the
one that freed it. 0 bytes into a block is the count of its object, kept or
let go of after the object went. Report it with both stacks. It holds a page
per block alive and checks up to 65,536 at once, which
`TONDO_HEAP_CHECK_BLOCKS` raises. If the value could have outlived a
region, run with `TONDO_CHECKS=1` or `tondo test --checks` to check both.
Look on stderr for any blocks or regions that went unchecked.

## Fix it

```edit orders.to
-    for at in 0..order.lines.length() + 1 {
+    for at in 0..order.lines.length() {
```

```mcp
check {"path": "orders.to"}
=> it compiles
run {"path": "orders.to"}
=> 30
```

A failure worth keeping out for good goes on to `runbook-regression`. A dump to
share is `dump_redact` first: it leaves where the program was, not what it held.
A crash in a job of CI or in a container, whose disk is gone when it ends, is
read from its log: `runbook-ci`.
