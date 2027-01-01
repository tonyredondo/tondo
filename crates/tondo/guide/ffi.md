# Calling C

`extern fn` declares a C function; calls go inside `unsafe`. `std.ffi` names
C's types.

```tondo
import std.console
import std.ffi

extern fn abs(value: ffi.CInt): ffi.CInt

fn main() {
    let result = unsafe { abs(-42) }
    console.println("{result}")
}
```

- `extern type Point = { x: ffi.CInt, y: ffi.CInt }` is a C struct by value.
- A Tondo function can be a C callback; C can call it from any thread. A
  panic in it ends the program, as it cannot go through C's frames: a
  callback that may panic has its own `recover`, and gives C an answer. A
  cancel of its task, or a `within` around the call of C whose time is over,
  waits until C returns: the callback goes on, and its waits too. One that may
  take long asks `tasks.cancelled()`, which says so there as well, or gives its
  wait a `within`: whoever cancels its task waits for it. Once the program ends,
  as `main` returns or for a panic or a signal, C holds neither: the cancel ends
  its waits, or the `within` of a cleanup that called C, its `defer`s run and C
  gets zeros from it.
- `[native] libraries = ["sqlite3"]` in `tondo.toml`, or `--link`, links a
  library. `tondo bind header.h` writes the `extern` declarations of a
  header for you.
- `Pointer[T]` and raw memory exist only inside `unsafe`.
- `extern fn chdir(path: ffi.CString): ffi.CInt ! os.Errno` fails with the
  system's error number when it gives -1, or null for a pointer: the call
  gives `err(os.Errno(2))`, shown `os error 2: No such file or directory`.
- `std.os.linux` already declares Linux's calls, constants and types, with
  C's names, for the build's architecture: `linux.epoll_create1(0)`,
  `linux.O_RDONLY`, and `linux.syscall(linux.SYS_getpid)` by number. Import
  it from a file of Linux, `name_linux.to`; `tondo api std.os.linux.<name>`
  shows one declaration.
- `std.os.unix`, from any file, has what Linux and macOS share, and safe
  calls on descriptors: `unix.open(path, unix.O_RDONLY)` gives a `unix.Fd`,
  which closes when its value goes; `unix.read(ref fd, mut into)`,
  `unix.write`, `unix.poll`, `unix.pipe()`, terminals and `unix.Mapping`.
- 0, 1 and 2 are always open in a program: one started without its input,
  output or error, as by `>&-`, has `/dev/null` there. In a library they are
  as its host has them.

## Loading a library as the program runs

`ffi.Library` loads a shared library, a plugin, while the program runs, and
gives its functions as `ffi.Function[F]`, called as the `extern fn` `F`:

```tondo
import std.console
import std.ffi

fn main(): !ffi.LibraryError {
    let program = ffi.Library.program()
    let length = unsafe { program.function[extern fn(ffi.CString): ffi.CSize]("strlen")? }
    console.println("{unsafe { length("tondo") }}")
}
```

- `Library.open("plugins/libkit.so")` loads a file, from the current
  directory unless the path is absolute, and never searches;
  `Library.named("z")` searches as the system does for `libz.so`
  (`ffi.libraryFileName`).
- A function keeps its library loaded. A library of `open` stays loaded until
  the program ends, unless Tondo built it; one that Tondo built, or of
  `unsafe { Library.openUnloadable(...) }`, is unloaded when nothing holds
  it, and `unsafe { library.close() }` unloads any now. A library that Tondo
  built ends its runtime first, with the `<name>_stop` its header declares.
- `function[F]` takes an `extern fn` type, and `has(name)` asks whether the
  library publishes a name. A `--static` or `--target` build cannot load
  libraries, and says so.

## Typed plugins

A trait with `@plugin.Contract` is a contract: a plugin implements it in a
library or a program of its own, and the program loads it while it runs.
What crosses is MessagePack, so each method takes `self` and gives
`T ! plugin.Error`, or `T ! (E | plugin.Error)` with an error of its own, of
types that are written and read.

```tondo
import std.console
import std.plugin

@plugin.Contract
pub trait Greeter {
    fn greet(self, name: String): String ! plugin.Error
}

type Polite = {}

impl Greeter for Polite {
    fn greet(self, name: String): String ! plugin.Error {
        "good morning, {name}"
    }
}

fn main() {
    console.println("{Polite {}.greet("Ada")}")
}
```

- The contract's module gets `GreeterPlugin`, which implements `Greeter` by
  calling the plugin: `GreeterPlugin.load("plugins/libpolite.so")` loads a
  library, `GreeterPlugin.start(process.command("polite"))` starts a
  program. A program serves with `serveGreeter(Polite {})` in its `main`; a
  library built with `tondo build --library` marks the function that gives
  its implementation, `@plugin.Export fn greeter(): impl Greeter { Polite {} }`.
- Loading compares the contract's fingerprint, its methods and every type
  they reach: a plugin built against another contract is
  `plugin.Error.Contract`. If the function marked `@plugin.Export` panics,
  `load` gives `plugin.Error.NotLoaded` with its message. A panic in a
  method gives `Panicked`. A program that ends gives `Closed`.
- A `GreeterPlugin` is shared by tasks; the program it started ends when its
  last copy goes.

## Interfaces of C, as COM's

An object of COM, or of .NET's profiling API, starts with a pointer to a
table of functions that each take the object first. A trait with
`@ffi.Interface` is one: its methods are the table's entries in order,
after those of the interface it requires, and its module gets
`NameObject`, which calls them on an object C made.

```tondo
import std.console
import std.ffi

@ffi.Interface(id: "6A1B2C3D-0000-4000-8000-00000000C0DE")
pub trait Counter: ffi.Unknown {
    fn add(self, by: Int32): !ffi.HResult
    fn total(self): Int ! ffi.HResult
}

/// An object C gave the program.
fn counted(object: Pointer[ffi.Void]): Int ! ffi.HResult {
    let counter = unsafe { CounterObject.of(object) }
    counter.add(40)?
    counter.total()
}

console.println("{CounterObject.Id} {ffi.HResult.NoInterface}")
```

- `tondo bind header.h` writes the traits of a header's interfaces, as
  MIDL writes them for C, with their ids from the header; one whose id the
  header does not give takes `--id Name=<GUID>`. Each method that gives
  `ffi.HResult` has a body giving `ffi.HResult.NotImplemented`, so a type
  implements only the methods it cares for.
- `ffi.Unknown` is `IUnknown`; an interface that requires it has an `id`,
  its GUID as the header writes it. `counter.unknown()` is the same object
  as an `ffi.Unknown`, and `CounterObject.Id` its identity, to give
  `queryInterface`.
- `: ffi.HResult` gives the number as it is (`S_FALSE` is `HResult.False`,
  not a failure); `: !ffi.HResult` fails when it is negative; `: T !
  ffi.HResult` gives C a last pointer for its `T`.
- Text of Windows and .NET is UTF-16: `ffi.toWide(text)` makes one, and
  `unsafe { ffi.fromWide(pointer, count) }` reads one. Into a buffer C
  gives, `ffi.writeWide(text, to: buffer, capacity: n)` writes what fits
  with its zero and gives the units of the whole text, as a `GetName`
  answers; `ffi.writeCString` does the same in bytes.
- A Tondo type implements one with an ordinary `impl`, of the methods it
  cares for when the others have bodies; `ffi.object(value)` gives C an
  object of it, whose table the compiler writes. For one that requires
  `ffi.Unknown`, the compiler writes `queryInterface`, `addRef` and
  `release`, and the value goes when the count reaches zero.

## Libraries for C

`tondo build --library` compiles a project without `main` into a shared
library, `lib<name>.so` (`.dylib` on macOS), a static one, `lib<name>.a`,
and their header, `<name>.h`. C calls its `pub extern fn`s, which have a
body, by their names:

```tondo library
import std.ffi

/// The words of `text`, separated by spaces.
pub extern fn words_count(text: ffi.CString): ffi.CSize {
    let words = unsafe { ffi.fromCString(text) }.split(" ")
    UInt64(words.length()) ?? 0u64
}
```

- Their parameters and results are C's types, as for an `extern fn`; a
  Tondo value goes to C as `ffi.context(value)`.
- The build prints how to link each: `cc app.c -L. -lwords ...` or
  `cc app.c libwords.a ...`. A program may also load the shared one with
  `dlopen`.
- Each call runs as a task on the thread that calls; it may wait, and the
  tasks it spawns go on after it returns.
- `<name>_stop()`, in the header, ends its runtime so that `dlclose` can
  unload it: its tasks are cancelled and run their `defer`s, its threads
  end. Without it the library stays loaded; `ffi.Library` calls it for you.
- `tondo check --library` and `tondo test --library` check and test it.
