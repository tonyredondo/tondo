# Pitfalls

Mistakes that come from other languages, the error each gives, and the fix.
Every error message says what to write; `tondo check --json` has it as data.
To port a program, `tondo guide runbook-port` has the method, and a runbook
for Go, C#, Rust, Python, TypeScript, Java, C++, Swift and Kotlin says what
each thing becomes.

| Elsewhere | Tondo |
|---|---|
| `let mut x = 0` | `var x = 0` |
| `while c { }`, `loop { }` | `for c { }`, `for { }` |
| `fn f() -> Int`, `fn(Int) -> Int` | `fn f(): Int`, `fn(Int): Int` |
| `fn id<T>(x: T)`, `Vec<T>`, `[T]` | `fn id[T](x: T)`, `Array[T]` |
| `HashMap<K, V>`, `{}` | `Map[K, V]`, `[:]` |
| `null`, `nil`, `None`, `Some(x)` | `none`, `some(x)` |
| `x as Int` | `Int(x)` |
| `\|x\| x * 2`, `lambda x: x * 2`, `x => { ... }`, `(x: Int) => x * 2` | `x => x * 2`; with statements or types a block, with no arrow: `(x) { ... }`, `(x: Int): Int { x * 2 }` |
| `struct P { }` and `impl P { fn m() }` | `type P = { }` and `fn P.m(self)` |
| `try`, `catch`, `throw` | `T ! E`, `?`, `match`, `fail error` |
| `defer func() { recover() }()` | `recover { ... }`, a `T ! Panic` |
| `async`, `await` | plain calls; `spawn f()` and `.wait()` |
| `go f()`, a promise nobody awaits | `spawn detached f()`; a plain `spawn` is waited at the end of its block |
| `switch` | `match` |
| `&&`, `\|\|`, `!x` | `and`, `or`, `not x` |
| `len(x)`, `x.len()`, `x.length` | `x.length()` |
| `` `${x}` ``, `"{}".format(x)` | `"{x}"` |
| a method guessed from another library | `tondo api String`, `tondo api std.http.Client`: its methods and an example |
| `if x not in seen: seen.append(x)`, `if (!list.includes(x)) list.push(x)` in a loop | a `Set` beside the array: `if seen.insert(x) { kept.push(x) }` (`check --performance`: W1023) |
| `queue.pop(0)`, `queue.shift()` in a loop | a `Deque` and `popFront()` (`check --performance`: W1024) |
| a line, a body, a decompression or a document read whole at any size or depth | bounded by default, and the error gives the `limits:` to raise (`tondo guide stdlib`, "Limits on data from outside"); what may be large is read as it comes: `body()`, `lines()`, `gzip.reader` |
| `re.compile(...)`, `new RegExp(...)` in a function | a context's field: `context Patterns = { words: regex.Regex = regex.Regex.compile(r"\w+")? }` (W1025) |

No semicolons; a newline ends a statement.

```tondo error E0002
fn main() {
    let x = 1;
}
```

`+` does not join strings: interpolate, `"Hello, {name}"`, or `a.concat(b)`.

```tondo error E1102
import std.console

fn main() {
    let name = "Ada"
    console.println("Hello, " + name)
}
```

`{...}` in a string interpolates. Write `{{` and `}}` for braces, or a raw
string `r"..."`; web routes use `:id`, not `{id}`. A `$` is a dollar:
`"hi $name"` prints it and the name as they are, and `W1022` says to write
`"hi {name}"`; `"${price}"` is a dollar and the price.

```tondo error E1001
fn main() {
    let route = "/users/{userId}"
}
```

No shadowing: a new binding needs a new name, also in inner blocks, closures
and patterns, and it cannot reuse the name of a function of the module or of
a module that the file imports: `import app.work as jobs` frees `work`.

```tondo error E1003
fn main() {
    let total = 1
    if total > 0 {
        let total = 2
    }
}
```

No `if let`: match the value.

```tondo error E0004
fn main() {
    let x: Int? = none
    if let some(v) = x {
    }
}
```

Patterns joined by `|` bind nothing: an arm per pattern that binds.

```tondo error E1202
enum Shape {
    Circle(Int)
    Square(Int)
}

fn size(shape: Shape): Int {
    match shape {
        Shape.Circle(r) | Shape.Square(r) => r
    }
}

fn main() {}
```

`some`, `none`, `ok`, `err` are lowercase; there is no `null`.

```tondo error E1001
fn main() {
    let x = Some(1)
}
```

A match covers every case; the error names the one missing.

```tondo error E1204
enum Color {
    Red
    Green
}

fn name(color: Color): String {
    match color {
        Color.Red => "red"
    }
}

fn main() {}
```

A trait's method is called with a dot, as `square.area()`. When two traits of a
value give the same method, the call names one: `Shape.area(square)`.

```tondo error E1004
trait Shape {
    fn area(self): Int
}

trait Land {
    fn area(self): Int
}

type Square = { side: Int }

impl Shape for Square {
    fn area(self): Int {
        self.side * self.side
    }
}

impl Land for Square {
    fn area(self): Int {
        0
    }
}

fn main() {
    let square = Square { side: 2 }
    _ = square.area()
}
```

What changes a collection needs `var`: `var items = [1, 2]`.

```tondo error E1411
fn main() {
    let items = [1, 2]
    items.push(3)
}
```

A call, or an `op=` on a field, an element, a slice or a map's entry,
reaches the place it changes before its other operands run, so an operand
that replaces or lends that value with `mut` or `var` is `E1403`;
`n += bump(var n)` on a whole binding adds to the `n` it read first. An `=`
into a field, an element, a slice or a map's entry reaches that place
before its value runs too, so the value cannot replace or lend what holds
it, nor can a slice's bounds: `xs[0] = grow(var xs)` is `E1403`,
`xs[0] = bump(mut xs[0])` is not. Compute it into a binding first,
`let size = grow(var items)`, then `items.push(size)`.

```tondo error E1403
fn grow(items: var Array[Int]): Int {
    items.push(0)
    items.length()
}

fn main() {
    var items = [1, 2]
    items.push(grow(var items))
}
```

A `defer { ... }` block takes a copy of each value it uses when the `defer`
runs, so it cannot change one, as Go's `defer func() { count++ }()` changes
`count`: that is `E1410`. Write the change where the block ends, or keep it
in a handle, as a `sync.Atomic`, whose own operations act on one shared
object: `defer { count.add(1) }`. Lending the handle to a function, which
may replace it, is `E1410` too.

```tondo error E1410
fn main() {
    var count = 0
    defer { count += 1 }
    _ = count
}
```

A guard neither changes (`E1403`) nor gives away (`E1401`) the value its
`match` looks at. Do it in the arm's body, or on a copy. An arm with a `ref`
binding does neither until it ends, nor does a `for` with them to its
collection: do it after the `match` or the `for`.

```tondo error E1403
fn grow(items: var Array[Int]): Bool {
    items.push(1)
    items.length() > 3
}

fn main() {
    var items = [1, 2]
    match items {
        [] => {}
        _ if grow(var items) => {}
        _ => {}
    }
}
```

A fallible call's result must be used: `?`, `match`, or `_ = call()`.

```tondo error E1303
enum E {
    Bad
}

fn risky(): Int ! E {
    fail E.Bad
}

fn main() {
    risky()
}
```

The same holds for an array, a map, a set, a deque, a tuple or an option of
results, for a `Group` of tasks that can fail, and for an arm of `select` whose operation may fail: name what it gives, or
write `let _ = job.wait() => ...`.

A generic body cannot drop a `T` either, since it may be a result where the
body is used: return it, or write `_ =`, which is right for every type.

```tondo error E1303
fn timed[T](work: fn(): T) {
    work()
}

fn main() {
    timed(() => Int.parse("x"))
}
```

An option of an option, `(T?)?`, has three states: `none`, `some(none)` and
`some(value)`. Generic code makes it, as `get` on a `Map[String, Int?]`, where
`none` is a missing key and `some(none)` a key whose value is `none`. Written
by hand, an enum of its own says what each state means:

```tondo
import std.console

enum Age {
    Unknown
    Withheld
    Known(Int)
}

fn ageOf(ages: Map[String, Int?], name: String): Age {
    match ages.get(name) {
        none => Age.Unknown
        some(none) => Age.Withheld
        some(some(age)) => Age.Known(age)
    }
}

fn main() {
    let ages: Map[String, Int?] = ["ada": 36, "bo": none]
    for name in ["ada", "bo", "cy"] {
        match ageOf(ages, name) {
            Age.Unknown => console.println("{name}: not in the list")
            Age.Withheld => console.println("{name}: no age given")
            Age.Known(age) => console.println("{name}: {age}")
        }
    }
}
```

There is no C-style `for`: `for i in 0..count`, `for condition`, `for`.

```tondo error E0004
fn main() {
    for (i = 0; i < 3; i++) {
    }
}
```

Keywords cannot be names: `match`, `test`, `suite`, `with`, `as`, `derive`,
`fail`, `select`, `spawn`, `defer`, `in`, `not`, `and`, `or`.

```tondo error E0004
fn main() {
    let match = 1
}
```

A method cannot share its name with a field: `fn User.displayName(self)`.

```tondo error E1505
type User = { name: String }

fn User.name(self): String {
    self.name
}

fn main() {}
```

Numbers do not convert by themselves: `Int(3.5)?`, `Float(n)`, `Byte(n)?`;
only a literal takes the type it is expected to have, a `Byte` too.

```tondo error E1102
fn main() {
    let x: Int = 3.5
}
```

A default value is a constant; for a computed one, take an optional
parameter and decide inside: `limit: Int? = none`.

```tondo error E1102
fn now(): Int {
    1
}

fn wait(limit: Int = now()) {}

fn main() {}
```

A public constant states its type: `pub const Max: Int = 10`.

```tondo error E1115
pub const Max = 10

fn main() {}
```

A function of a script does not see the script's bindings: pass them.

```tondo error E1001
import std.console

let name = "Ada"

fn greet() {
    console.println("Hello, {name}")
}

greet()
```

A line that starts with `+`, `*`, `and` or another binary operator
continues the one before, but one that starts with `-` is a negative value
of its own, as a `match` arm's `-1 =>`: a subtraction that goes on to the
next line ends the first with `-`. A negative value that nothing uses warns
(`W1014`).

```tondo
fn total(price: Int, discount: Int, fee: Int): Int {
    price -
        discount
        + fee
}

fn main() {}
```

A query of `std.sql` is a string literal where a `sql.Query` is expected,
whose values are parameters; a `String` built before is only text. Keep a
part of a query as a `sql.Query`: `let wanted: sql.Query = "id > {min}"`.

```tondo error E1102
import std.sql

fn names(db: sql.Database, min: Int): Array[String] ! sql.SqlError {
    let text = "SELECT name FROM users WHERE id > {min}"
    db.query[String](text)?
}

fn main() {}
```

A type can take a name of the prelude that a domain uses too, as `Key`, `Range`,
`Command`, `Group` or `Pipeline`, and in its module it is that type. It cannot
take the language's own vocabulary: `Int`, `String`, `Array`, `Option`, `Copy`,
`Display`, `Failure` and the like. Name it after what it holds.

```tondo error E1005
pub type Copy = { id: String }

fn main() {}
```

A function that gives a text writes nothing: `cli.markup("[red]no[/]")` alone
shows nothing, and `W1018` says so. Print what it gives, with
`console.println(cli.markup("[red]no[/]"))`, or discard it with `_ = ...`.
