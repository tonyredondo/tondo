# Types

## Scalars

`Int` (64-bit, overflow panics) and `UInt`, its unsigned twin; `Int8` to
`Int128` and `UInt8` to `UInt128` (`42u128`), every one as complete as `Int`;
`Float` (64-bit), `Float32`, `Bool`, `Char` (a Unicode scalar), `Byte`,
`String`, `Unit` (`()`), `Never`. Conversions are explicit: `Float(n)` cannot
fail; `Int(x)`, `Byte(n)` and other narrowing ones return
`T ! NumericConversionError`. Where a `Byte` is expected, a literal from 0
to 255 is one: `let magic: Array[Byte] = [0x89, 0x50]`; a `Byte` has no
arithmetic, and an `Int` becomes one with `Byte(n)?`.

Every number has the same operations in every width (`tondo api prelude`
lists them): arithmetic that wraps, checks or saturates instead of
panicking (`h.wrappingMul(prime)`, `a.checkedAdd(b)`, `n.saturatingSub(1)`),
bits (`countOnes`, `rotateLeft`, `reverseBytes`), bytes
(`id.toBytes()`, `UInt.fromBytes(bytes, at: 8)`), text in any base
(`UInt8.parse("ff", radix: 16)`, `n.toString(radix: 2)`) and conversions
that keep the low bits or the nearest value (`UInt.wrapping(-1)`,
`UInt8.saturating(300)`).

## Records, newtypes and aliases

```tondo
import std.console

/// A record: named fields; `priv` hides one from other modules.
pub type User = {
    name: String
    age: Int
    priv password: String
}

/// A newtype: a distinct type over another, built with `UserId(7)`.
pub type UserId = Int

/// A constant of the type, read as `UserId.Nobody`.
pub const UserId.Nobody: UserId = UserId(0)

/// An alias: another name for the same type.
alias Pair = (Int, String)

/// A type is built by calling it: this function, named as the type. Other
/// functions and methods are declared outside it too.
fn User(name: String): User {
    User { name, age: 0, password: "" }
}

fn User.describe(self): String {
    "{self.name} ({self.age})"
}

/// `mut self` changes the receiver's fields.
fn User.birthday(mut self) {
    self.age += 1
}

fn main() {
    var ada = User("Ada")
    ada.birthday()
    let older = ada with { age: 40 }            // a copy with changes
    let age = 41
    let later = ada with { age }                // `age: age`, as in a literal
    let id = UserId(7)
    let pair: Pair = (id.value, "seven")
    console.println("{ada.describe()} {older.age} {later.age} {pair.1} {id == UserId.Nobody}")
}
```

Values are copied on assignment (collections and strings share storage until
changed). A record with a `priv` field cannot be built outside its module:
give it a constructor function.

A field may have a default, a constant, which a literal that leaves the
field out takes, and decoding too when the input lacks it. Outside its
module, a literal leaves out the `priv` fields, so a record whose `priv`
fields all have defaults can still be built there:

```tondo
import std.console

pub type Options = {
    host: String
    port: Int = 8080
    tags: Array[String] = []
    proxy: String? = none
    priv retries: Int = 3
}

let options = Options { host: "localhost", port: 9000 }
console.println("{options.host}:{options.port} {options.retries}")
```

## Enums

```tondo
import std.console

pub enum Payment {
    Cash
    Card(String)
    Transfer { iban: String, reference: String }
}

fn label(payment: Payment): String {
    match payment {
        Payment.Cash => "cash"
        Payment.Card(number) => "card {number}"
        Payment.Transfer { iban, reference } => "transfer {iban} {reference}"
    }
}

fn main() {
    console.println(label(Payment.Card("4242")))
}
```

A record and an enum show themselves, with no `impl Display` to write,
when each of their parts does: `"{user}"` is `User { name: Ada, age: 36 }`,
`"{payment}"` is `Card(4242)`, `Transfer { iban: ES00, reference: rent }` or
`Cash`, and `"{level}"` with `Level.High` is `High`, as for the library's.
A `priv` field shows in its module's code and is `…` in another's, also in
a function of another module that takes a `T: Display`, as `join`; a
`@secret` one is `<secret>`, and so is a value of a `@secret` type. A type with a part that has no `Display`, as a
`fn()`, has none. Its own `impl Display`, in its module, wins: write one
for a text meant for people.

## Optional values, results and unions

- `T?` is `Option[T]`: `some(value)` or `none`. Where a `T?` is expected, a
  `T` becomes one by itself: `limit: 3`, `return user`; `some(...)` there warns.
- `T ! E` is `Result[T, E]`: `ok(value)` or `err(error)`; `!E` alone has no
  success value. See `tondo guide errors`.
- `A | B` is a union of types; `match` on the member's type with `Int(n)`.
  `"{value}"` shows the member it holds, when every member has `Display`.
  A type parameter is no member of one, nor are two types that may be the
  same, as `Array[T] | Array[Int]`: declare an enum, `enum Failed[E] {
  Own(E), Other(Third) }`.

```tondo
import std.console

fn describe(value: Int | String): String {
    match value {
        Int(n) => "the number {n}"
        String(s) => "the text {s}"
    }
}

fn main() {
    console.println(describe(4))
    console.println(describe("four"))
}
```

## Identity with `Ref[T]`

Values have no identity: two equal records are the same, and copying one
copies it. `Ref(value)` gives a value an identity that its copies share.
`==` and hashing compare identities, so a `Ref` is a map key whatever it
holds, and `reference.value` reads the value, which never changes. What
changes goes in a `sync.Mutex` (see `tondo guide tasks`). Values that refer
to each other in a cycle, such as two people in each other's list of
friends, are freed like any other once nothing uses them. `WeakRef(ref)`
refers to the same object without keeping it alive, for caches:
`weak.get()` gives the `Ref` while the object lives, `none` after.

```tondo
import std.console

type Module = { name: String, imports: Array[Ref[Module]] }

fn main() {
    let util = Ref(Module { name: "util", imports: [] })
    let http = Ref(Module { name: "http", imports: [util] })
    let json = Ref(Module { name: "json", imports: [util] })
    // `util` is one module with two importers, not two equal copies.
    console.println("{http.value.imports[0] == json.value.imports[0]}")
    let other = Ref(Module { name: "util", imports: [] })
    console.println("{util == other} {util.value.name == other.value.name}")
}
```

## Generics and traits

```tondo
import std.console

trait Shape {
    fn area(self): Float

    /// A default method.
    fn describe(self): String {
        "a shape of area {self.area()}"
    }
}

type Square = { side: Float }

impl Shape for Square {
    fn area(self): Float {
        self.side * self.side
    }
}

/// `Display` makes a type usable in `"{value}"`.
impl Display for Square {
    fn display(self): String {
        "square {self.side}"
    }
}

type Box[T] = { value: T }

fn largest[T: Ordered](items: Array[T]): T? {
    var best: T? = none
    for item in items {
        best = match best {
            some(current) if current >= item => current
            _ => item
        }
    }
    best
}

fn total[S: Shape](shapes: Array[S]): Float {
    var sum = 0.0
    for shape in shapes {
        sum += shape.area()                     // a bound's methods by dot
    }
    sum
}

fn main() {
    let square = Square { side: 2.0 }
    console.println(square.describe())          // and on a value, when one trait gives it
    console.println("{square} {total([square, square])} {largest([3, 9, 4])}")
    let boxed = Box { value: "x" }
    console.println(boxed.value)
}
```

A trait may require others, `trait Shape: Display { ... }`: implementing it
needs an `impl Display` too, and a bound `S: Shape` gives `Display`'s methods
as well.

A function without `self` of a generic type, `fn Box[T].empty(): Box[T]`,
takes `T` from its arguments or from the type expected; when neither gives
it, write it after the type: `Box[Int].empty()`.

A method declared after a trait, with the trait as its owner, can ask more of
the trait's parameter than the trait does, and is a method of the
implementations that meet the bound: this is how an iterator of numbers has
`sum()` and one of records does not. Only the trait's module declares them,
and an `impl` does not write its own.

```tondo
trait Pile[T] {
    fn items(self): Array[T]
}

/// The largest thing of a pile, when its things compare.
fn Pile[T: Ordered].largest(self): T? {
    self.items().max()
}

type Scores = { values: Array[Int] }

impl Pile[Int] for Scores {
    fn items(self): Array[Int] {
        self.values
    }
}

fn main() {
    assert(Scores { values: [3, 9, 4] }.largest() == some(9))
}
```

The prelude's traits: `Display`, `Ordered` (`compare`), `Iterator[T]`
(`next`), and the arithmetic. A type that implements `Ordered`, and a
`T: Ordered`, gets `<`, `<=`, `>` and `>=`, which compare by it. `Copy`, `Equatable`, `Key`, `Send` and `Share`
are capabilities the compiler works out: a type has them when its parts do.
What a body needs of `Send` and `Share` is worked out too, and asked of the
types its callers give, so `fn later[T](x: T): fn(): T { () => x }` writes no
bound; `tondo api` shows it as `T: Send`. It is written in an `impl[T: Send]`,
in a trait's method and in an `impl ... + Send` result, whose users do not see
the body; the error says where.
A `Pointer` is not `Send`, nor is what holds one, as a `sync.Mutex` of it, which
then stays in its task; the error given to `context` and what goes in a
`reflect.Value` have to be `Send`.

A bound on a type's parameter is asked of each argument it is given, where the
type is written and where an expression makes one. Generic code that names the
type writes the same bound, here `sealed[T: Display]`:

```tondo error E1105
type Box[T: Display] = {
    value: T
}

fn sealed[T](value: T): Box[T] {
    Box { value }
}
```

## Arithmetic on your types and generic numbers

A type that adds, as an amount or a vector, implements `Additive` (`zero`,
`plus`, `minus`) and gets `+`, `-`, `+=` and `values.sum()`. One that also
multiplies and divides, as a fraction or a decimal, implements `Number`
(`one`, `fromInt`, `times`, `dividedBy`), which requires `Additive`, and gets
`*`, `/` and integer literals: `price * 2`. No other operator is opened to
your types. Every number is both; a duration is `Additive`. A number whose
division keeps the fraction, as every float, `math.Decimal` or your exact
fraction, is also `Fractional`, which asks for nothing more: what divides to
give a part of a whole, as a mean, asks for it, since an `Int` would round.

```tondo
fn mean[T: Fractional](values: Array[T]): T {
    values.sum() / Number.fromInt[T](values.length())
}

/// Every integer of every width, with all an integer has: `%`, bits, `T.Max`.
fn hex[T: Integer](value: T): String {
    value.toString(radix: 16).padStart(T.Bits / 4, fill: "0")
}
```

There is no generic unary minus: write `0 - x`.

`math.BigInt` is an integer of any size and `math.Decimal` an exact decimal,
for money: both are `Number`, and a literal where one is expected is exact,
`let price: math.Decimal = 19.99`, so `price * 3` is `59.97` and `price < 20`
holds. `"{price:.2}"`
fixes its decimals; `price.round(2)` and `price.divide(by, 4)` round half
to even unless told otherwise.
