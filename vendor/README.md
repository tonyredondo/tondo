# Vendored crates

`cranelift-codegen/` is Cranelift's code generator 0.137.0, from crates.io,
with these changes, which the workspace's `[patch.crates-io]` puts in place
of the published crate. Tondo checks every addition, subtraction and
multiplication of integers:

- a branch on the overflow of `sadd_overflow` or `ssub_overflow` is one
  instruction, `jo` on x86-64 and `b.vs` on arm64, as Cranelift already
  does for `uadd_overflow` and the multiplications, where it cost a `seto`,
  a `test` and a jump;
- `smul_overflow` of 32 or 64 bits on x86-64 is the two-operand `imul`,
  which sets the overflow flag the same, in one micro-op and without `rdx`.

And a multiplication by 3, 5, 7 or 9, as a remainder by a constant makes
one, is a shift and an addition or a subtraction, as one by a power of
two is a shift already: a multiplication waits for the one unit that
multiplies.

A multiplication of a float by 2.0 is its sum with itself, which needs no
constant. A float constant is not made again in every block that uses it,
as an integer is, which costs nothing where an instruction takes it as an
immediate: making a float costs two instructions on x86-64, in each turn
of a loop, where computing it once keeps it in a register. And equal
constants that instructions read from memory, as x86-64 reads a float's,
are emitted once, however many read them.

A value plus a sum with a constant, as a loop's running total plus its
counter and a step, is a `lea` of the inner sum and an `add` of the value
on x86-64, not one `lea` of a base, an index and an offset, which takes two
cycles on AMD's cores and three on older Intel ones: the total waits one
cycle a turn instead of two.

And a pass of its own, `src/tondo_select.rs`, which `src/context.rs` runs
after the e-graph's: a branch whose two ways compute a few integers,
without failing, touching memory or calling anything, chooses between
them with `select`, `cmov` on x86-64 and `csel` on arm64, rather than
jumping. A way's checks stay, and fail when that way would have run.

The rules are marked `Tondo:` in `src/isa/x64/inst.isle`,
`src/isa/x64/lower.isle`, `src/isa/aarch64/inst.isle`,
`src/isa/aarch64/lower.isle`, `src/opts/arithmetic.isle`,
`src/opts/remat.isle` and `src/prelude_opt.isle`, and the constants'
merging in `src/machinst/vcode.rs`.

For `tondo asm`, which counts what a turn of a loop runs, `src/machinst/vcode.rs` says where
the cold blocks start when `machine_code_cfg_info` is set, and keeps each block's start with
the block it is: Cranelift wrote the starts in the order it emits the blocks, cold ones last,
and read them by index, so that with a cold block the edges of the blocks after it took other
blocks' starts. Both are marked `Tondo:`.

A source location one before its function's first is refused in debug builds, in
`src/ir/sourceloc.rs`, marked `Tondo:`: kept as its distance from that one, it
read as no location, and its code lost its line.

And a feature, `isle-rules`, marked `Tondo:` in `Cargo.toml` and
`build.rs`, has each ISLE rule that matches log itself, as `trace-log`
does but without regalloc2's logs: `tondo asm --rules`, in a `tondo` built
with its feature `rules`, counts them by function.

Only the code of x86-64 and arm64 is kept; the build still compiles every
target's ISLE, so the `.isle` files of the others stay.

The instructions of `std.cpu.x64` and `std.cpu.arm64` are here too, as
Cranelift has none of them. `cranelift-codegen-meta/` 0.137.0, which
defines the generator's instructions and settings, has the CLIF of each in
`define_tondo` of `src/shared/instructions.rs`: `crc32c8`, `crc32c64` and
`spin_hint` for both, `x86_pdep`, `x86_pext`, the four `x86_aes*` and
`x86_pclmulqdq` for x86-64, and the four `aarch64_aes*` and
`aarch64_pmull64` for arm64; and the settings `has_aes` and `has_pclmulqdq`
in `src/isa/x86.rs`. `cranelift-assembler-x64-meta/` 0.137.0, from which
the assembler of x86-64 is made, has their instructions in
`src/instructions/tondo.rs`, with the features `aes` and `pclmulqdq`, and
`cranelift-assembler-x64/` is the published crate, kept beside it so that
it builds from this one. Their lowering is marked `Tondo:` in
`src/isa/x64/lower.isle` and `src/isa/aarch64/lower.isle`, and arm64's
instructions, `TondoRRR`, `TondoRRMod`, `TondoRR` and `Isb`, in
`src/isa/aarch64/inst.isle` and `inst/`, with their encodings from the
Arm Architecture Reference Manual, as `llvm-mc` gives them too.

Two operands of x86-64 are no longer taken as aligned, as an SSE
instruction faults on one in memory that is not a multiple of 16: that of
`cmpps` and `cmppd`, which the assembler's meta crate declared without
`align`, and an address in a stack slot, which Cranelift took as aligned
and Tondo aligns to 8, so that a vector in a record's frame could be read
from where no SSE instruction may read it.

And the vectors of 256 bits on x86-64 with AVX2, which `std.simd` makes
and Cranelift does not: their VEX.256 instructions, with operands `ymm1`
to `ymm3`, `ymm_m256` and `m256`, in `src/instructions/wide.rs` of the
assembler's meta crate; the lowering of each operation in
`src/isa/x64/wide.isle`, with the type `XmmMem256`, and their constants;
their loads, stores and moves in `src/isa/x64/inst/mod.rs`, and their
place among arguments and results; in `src/machinst/abi.rs` and the x64
emission, marked `Tondo:`, the whole spills of a function that has one
and its `vzeroupper` before calls and returns that pass none; and the
extractor `ty_vec256` in `src/prelude.isle`, with which the optimizer
makes their constants (`src/prelude_opt.isle`, `src/opts/arithmetic.isle`).

And where a debugger finds a value, `value_labels_ranges`, in
`src/machinst/vcode.rs`, marked `Tondo:`: a range that ends in a cold block
ends where the cold blocks start, not at the end of the function, which
covered them with places the values had left; and a cold block that only
its branch reaches, as the panic of a failed check, gets the places the
values had at the branch, until an instruction or a move of the block
writes over them or a call clobbers them, with no instruction more, so that
a dump there shows them. And in `src/ir/dfg.rs`, the labels of a value that
became an alias, as a variable's copy of another does once its block's
parameter goes, are the final value's, where Cranelift discarded them: a
dump finds the copy where the original is. And in
`src/egraph/elaborate.rs`, the labels of a value the optimizer replaced,
as `round * 2` made from the value before, go to the value code makes in
its place, where they stayed on one no code makes.
There too, a copy of an instruction, made to place it with its constant
beside it, is of its original's line, where it was of none.

This copy is where an optimization that Tondo's code needs and Cranelift
lacks is written, as a rule marked `Tondo:`. To move to a newer Cranelift:
copy the published crates here, drop `src/isa/riscv64`, `src/isa/s390x` and
`src/isa/pulley_shared` but their `.isle` files, and add the rules and the
instructions again, but those Cranelift has by then.

`libmimalloc-sys/` is the crate of that name, 0.1.49, from crates.io, with
mimalloc 3.6.1 in `c_src/mimalloc/v3` in place of the 3.3.2 it carries: its
`include` and `src` directories and its license, as upstream tags them. From
3.4.4 on, mimalloc finds a thread's heap on macOS through a key of POSIX
threads of each copy, read with assembly, rather than through fixed slots of
the thread's storage, which every copy in a process shares: a library of
Tondo that a program of Tondo loads then keeps a heap of its own. Two changes,
marked `Tondo:`: the size of a block, which a string being built asks for
each time it grows, skips the division that finds where a block starts on a
page that has no pointer inside a block, as 3.3 did, which made building a
string of 100 parts 5% slower; and the build script compiles the C again when
it changes. And one more, on x86-64 Linux: the map of its pages covers 48 bits
of addresses, not 47, as qemu gives a program those of an arm64 host. And the
destructor of a thread's key counts itself, for a library that is unloaded, whose
heap is destroyed, to wait for the threads that are in it. The build script also compiles the C a second time for glibc, for the libraries that
Tondo builds, with the thread-local model that `dlopen` always has room for.
`c_src/mimalloc/v2` and the rest are as published.
