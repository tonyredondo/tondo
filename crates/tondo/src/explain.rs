//! `tondo explain <code>` (toolchain 7.13): what a code of a diagnostic or
//! a panic means, from the registry of language specification 22.2 and the
//! testing specification 14, with the examples of it the guide has.

/// Each code: its stable name, and the condition it reports.
pub const CODES: &[(&str, &str, &str)] = &[
    ("E0001", "invalid-utf8", "A source file has a byte that is not valid UTF-8."),
    ("E0002", "invalid-token", "A character or sequence that is no token of the language."),
    ("E0003", "malformed-literal", "A number, string, character or interpolation literal is malformed."),
    ("E0004", "invalid-syntax", "The tokens do not form what the grammar requires there."),
    ("E0005", "invalid-operator-chain", "A chain of operators the language forbids, such as a chained comparison."),
    ("E0006", "invalid-source-form", "A file mixes, or is used as, the wrong form: module, script or snippet."),
    (
        "E0007",
        "invalid-allow",
        "A `// tondo: allow` comment without the codes of warnings or without why: `// tondo: allow W1004: the name C gives it`.",
    ),
    (
        "E0008",
        "invalid-command",
        "A command literal, `$( )`, holds what a shell does and no shell runs it: a variable, a pattern of files, `&&`, `;`, or a redirection or stage out of place.",
    ),
    (
        "E0009",
        "misplaced-dependency",
        "A `// tondo: dependency` comment where nothing reads it: below a script's code, as a script's dependencies are read from its top, or in a file of a project, whose dependencies are in tondo.toml. Move it to the top of the script, or run the `tondo add` the error gives.",
    ),
    ("E1001", "unknown-name", "No visible declaration has the name."),
    ("E1002", "duplicate-name", "Two declarations take the same name in the same namespace and scope."),
    ("E1003", "shadowing", "A declaration would hide a binding that is still visible."),
    ("E1004", "ambiguous-name", "More than one visible declaration could be meant, and the name does not say which."),
    ("E1005", "reserved-name", "A declaration takes a contextual or intrinsic name the language reserves."),
    ("E1006", "import-cycle", "Modules import each other in a cycle."),
    ("E1007", "invalid-import-position", "An import comes after another declaration or a statement."),
    (
        "E1008",
        "invalid-module-path",
        "An import's path names no module available to the program: one that does not exist, or one with `internal` \
         in its path, which only the modules of its own package import.",
    ),
    ("E1101", "missing-type-context", "A type cannot be inferred in one way only, as of an empty literal."),
    ("E1102", "type-mismatch", "A value's type is not the exact type expected there."),
    ("E1103", "invalid-conversion", "A conversion the language does not allow."),
    ("E1104", "invalid-generic-arguments", "Generic arguments in the wrong number, order or binder."),
    ("E1105", "unsatisfied-bound", "A type does not implement a trait, capability or protocol it must."),
    ("E1106", "recursive-alias", "Transparent aliases refer to each other in a cycle."),
    (
        "E1107",
        "nonproductive-type",
        "A recursive nominal type has no finite base case, or a generic one contains itself with ever larger type \
         arguments.",
    ),
    ("E1108", "invalid-function-coercion", "A closure cannot become the `fn(...)` type expected."),
    ("E1109", "uninitialized-binding", "A binding is declared without a value."),
    ("E1110", "trait-is-not-a-value", "A trait is used as the type of a value outside a constraint."),
    ("E1111", "overlapping-impl", "Two `impl` headers apply to the same types."),
    (
        "E1112",
        "nonterminating-trait-resolution",
        "Trait bounds that refer to each other without ever shrinking, or a generic function that calls itself with \
         ever larger type arguments.",
    ),
    ("E1113", "invalid-iterator-implementation", "A type would be an `Iterator` of more than one element type."),
    ("E1114", "invalid-impl-contract", "An `impl` does not match its trait exactly, or breaks the orphan rules."),
    ("E1115", "invalid-declaration", "A declaration is malformed in a way no more specific code names."),
    ("E1116", "duplicate-map-key", "A map literal repeats a constant key."),
    ("E1117", "invalid-opaque-result", "An opaque result has no single concrete type, or breaks its bounds."),
    (
        "E1118",
        "invalid-format",
        "The format of an interpolation does not read, or has an option its value's type does not take.",
    ),
    (
        "E1119",
        "invalid-plugin",
        "A plugin's contract holds what cannot cross, or `@plugin.Export` is not on the one function that gives its implementation.",
    ),
    (
        "E1120",
        "vector-kept-in-place",
        "A `Vector[T]` or `Mask[T]` in a field, an element, an option, a tuple, a channel, a capture or a function's type.",
    ),
    ("E1201", "refutable-binding-pattern", "A pattern that can fail is used where one that cannot is required."),
    ("E1202", "invalid-pattern", "A pattern's form does not fit the value matched or its place."),
    ("E1203", "unreachable-match-arm", "An arm of `match` is covered by the arms before it."),
    ("E1204", "non-exhaustive-match", "The arms of `match` do not cover every case."),
    ("E1205", "invalid-control-transfer", "`return`, `break`, `continue` or `fail` has nowhere to go."),
    ("E1206", "invalid-for-source", "A `for` loop's header, pattern or source does not allow what it asks."),
    ("E1301", "incompatible-error-propagation", "`?` cannot pass on its error through the function's result."),
    ("E1302", "invalid-fail-context", "`fail` where no compatible error can leave."),
    (
        "E1303",
        "discarded-result",
        "A `Result`, or an array, a map, a set, a deque, a tuple, an option, a `Join` or a `Group` that holds results, is dropped as a statement, unused and without `_ =`, as is in a generic function a value of a type parameter that may be one; or an arm of `select` whose operation may fail has no pattern; or a `spawn detached` of a call that can fail is written without `_ =`.",
    ),
    (
        "E1304",
        "invalid-result-construction",
        "`ok`, `err`, `some` or `none` without a single context or a valid payload.",
    ),
    ("E1305", "invalid-panic-code", "The literal `code` of `panic` is not a code of the program's own."),
    (
        "E1306",
        "value-without-effect",
        "A statement, or the end of a block with no value, is a value with no call in it, which does nothing.",
    ),
    ("E1401", "use-after-move", "A binding is used after its value moved away."),
    ("E1402", "invalid-borrow-lifetime", "A loan escapes, outlives what it lends, or crosses a boundary it may not."),
    ("E1403", "overlapping-mutable-borrow", "Loans that cannot overlap provably do."),
    ("E1405", "duplicate-assignment-destination", "Destinations that must differ overlap."),
    (
        "E1406",
        "invalid-affine-transfer",
        "A partial, duplicated or unconfirmable move of a value that cannot be copied.",
    ),
    ("E1407", "invalid-call-mode", "A callable needs `CallMut` or `CallOnce`, which its place does not allow."),
    (
        "E1410",
        "invalid-defer",
        "A `defer` that is not a call or a block, lends, changes what it captures, returns or can fail.",
    ),
    ("E1411", "invalid-assignment-target", "What is assigned to does not allow the write the assignment needs."),
    ("E1501", "inaccessible-symbol", "A declaration or field exists but is not visible from this module."),
    ("E1502", "invalid-public-construction", "A construction from outside names or sets private state."),
    ("E1503", "private-type-in-public-api", "A public signature shows a type that is not public."),
    ("E1504", "invalid-method-owner", "This module cannot declare an inherent method of that type."),
    ("E1505", "member-name-conflict", "A field, method or variant breaks the uniqueness of its type's members."),
    ("E1506", "redundant-private-field", "A field is `priv` in a type that is not `pub`, which only its module sees."),
    ("E1605", "non-send-transfer", "A value that is not `Send` enters a task or goes through a channel."),
    ("E1609", "loan-to-task", "`spawn` is given an argument or receiver lent with `ref`, `mut` or `var`."),
    ("E1611", "invalid-spawn-operand", "`spawn` is not followed by a call."),
    ("E1612", "invalid-select-operand", "An arm of `select` is not `receive`, `send`, `wait`, `next` or `sleep`."),
    ("E1613", "invalid-select-shape", "`select` is empty, repeats `else`, puts it before an arm, or binds refutably."),
    ("E1615", "conflicting-select-ownership", "Two arms of `select` take the same owner in incompatible ways."),
    (
        "E1616",
        "invalid-context-declaration",
        "A field of a context has no initial value, is not `Send` or `Copy`, has an annotation other than `@log` and `@label`, or one whose type has no `Display` or whose initial value is computed, or initial values read each other.",
    ),
    ("E1617", "invalid-context-change", "`with Name { ... }` names something that is not a context."),
    (
        "E1618",
        "invalid-annotation-declaration",
        "An annotation declares a `priv` field, one of a type without constants, or a default that is not a constant.",
    ),
    (
        "E1619",
        "invalid-annotation",
        "An annotation that is not declared or visible, written twice on a thing, with an argument that is not a constant or that `meta` cannot read, or one of the language's out of its place.",
    ),
    ("E1620", "wait-or-cancel-without-errors", "`waitOrCancel()` is called on tasks that cannot fail."),
    (
        "E1621",
        "wait-used-as-result",
        "What `wait()` gives of tasks that can fail is used as one result. A `wait()` whose value is discarded, `_ = group.wait()`, is not caught: it now waits for every task without cancelling any.",
    ),
    (
        "E1622",
        "invalid-within",
        "A `within` with two deadlines or two limits, or with what is neither a deadline nor a limit of tasks.",
    ),
    ("E1623", "for-without-value", "A `for` where a value is wanted whose body does not end with a value."),
    ("E1701", "unsafe-operation-outside-region", "A raw operation outside an `unsafe` region."),
    ("E1702", "invalid-unsafe-contract", "A signature or capture does not show the `unsafe` contract it needs."),
    ("E1703", "invalid-c-type", "A type that does not cross to C in a C declaration, or an opaque type built or read."),
    (
        "E1704",
        "invalid-extern-declaration",
        "An `extern fn` or `extern type` with generics, a receiver, modes, defaults or annotations it cannot have.",
    ),
    (
        "E1705",
        "invalid-callback",
        "A value C cannot call, as a closure with captures, where an `extern fn(...)` is expected.",
    ),
    (
        "E1706",
        "duplicate-c-symbol",
        "Two functions C calls by symbol share it, or one takes `main` or a symbol starting with `tondo_`.",
    ),
    (
        "E1707",
        "invalid-interface",
        "A trait with `@ffi.Interface` that a table of C cannot be: it has type parameters, requires more than \
         one trait or one that is not an interface, has no identity while it requires `ffi.Unknown`, or a \
         method that does not take `self` or whose values do not cross to C, or that fails with other than \
         `ffi.HResult`.",
    ),
    (
        "E1708",
        "invalid-guid",
        "Text written where a GUID is, as the identity of `@ffi.Interface(id: \"...\")` or a literal of \
         `ffi.Guid.parse`, that is not one: a GUID is written `8-4-4-4-12` in hexadecimal, in braces or not.",
    ),
    ("E1801", "script-imported-as-module", "A file with statements at its top level is imported as a module."),
    ("E1802", "duplicate-main", "The program has more than one entry point."),
    ("E1803", "invalid-main", "`main` exists, but its visibility, parameters, modifiers or result are not allowed."),
    ("E1804", "invalid-top-level-statement", "A module that is not the root has statements at its top level."),
    ("E1805", "invalid-shebang", "A `#!` line that is not the first line, or not in a root script."),
    ("E1806", "missing-main", "A program to run has no valid `main` and no root script."),
    ("E1807", "library-without-functions", "A library for C publishes no `pub extern fn` with a body."),
    (
        "E1808",
        "system-signature-mismatch",
        "A declaration of a file of one system differs from the one of the same name for another system.",
    ),
    (
        "E1809",
        "unguarded-processor-feature",
        "`main`, a test, a `pub extern fn`, a trait's method or a function used as a value needs a feature of the processor.",
    ),
    (
        "E1901",
        "nonconstant-expression",
        "A `const`, or an argument that must be a constant, uses what cannot be known while compiling.",
    ),
    ("E1902", "constant-cycle", "Constants depend on each other in a cycle."),
    ("E1903", "constant-panic", "Evaluating a constant would panic."),
    (
        "E1904",
        "invalid-embed",
        "`std.embed` gets a path that is not a literal, leaves the package or does not exist, a directory for a file or the other way round, or a file that is not UTF-8 for `text`.",
    ),
    (
        "E1905",
        "invalid-time-pattern",
        "A literal pattern of `std.time`'s `format` or parsing has a directive that does not exist, or one to parse reads no whole date; or a literal locale has no names.",
    ),
    (
        "E1906",
        "invalid-template",
        "A template of `std.template` does not read, has no text when the program compiles, or writes a value where HTML takes none.",
    ),
    (
        "E1907",
        "invalid-markup",
        "A literal markup of `cli.markup` has a style that does not exist, is not closed or closes none, or comes from a value.",
    ),
    (
        "E1908",
        "invalid-validation-rule",
        "A rule of `std.validate` is on a field it does not apply to, its `min` is above its `max`, an integer has a fraction as its bound, or its pattern does not compile; or a type that implements `validate.Rules` writes its own `Reflect` without `reflectRules`, by which `validate.check` asks them.",
    ),
    ("E1909", "invalid-pattern", "The literal pattern of `Regex.compile` is not in the dialect of `std.regex`."),
    (
        "E1910",
        "invalid-protobuf-message",
        "A protobuf message has a field without a number, a number used twice or outside 1 to 536870911, a type or encoding protobuf cannot write, or a protobuf enum a variant without a number.",
    ),
    (
        "E1911",
        "invalid-proto-file",
        "A `.proto` file does not read as proto2 or proto3, imports a file the package does not have, or names a type that none of its files declares.",
    ),
    (
        "E1912",
        "method-not-a-tool",
        "A `pub` method of a value `std.mcp` serves cannot be a tool: reflection cannot build its arguments or show its result.",
    ),
    ("E2001", "test-node-outside-test-source", "A `suite` or `test` in a source that is not a test source."),
    ("E2002", "duplicate-test-node", "Two suites or tests have the same identity among their siblings."),
    (
        "E2003",
        "invalid-test-source-declaration",
        "A test source exports API or is used by the program, or the program imports `std.testing`.",
    ),
    ("E2004", "empty-test-suite", "A suite has no member."),
    (
        "E2005",
        "invalid-suite-capture",
        "A member of a suite captures a `var`, a loan, an affine value, or a type that is not `Copy + Send + Share`.",
    ),
    (
        "E2006",
        "bench-outside-test-body",
        "`testing.bench` is called outside a test's own body: in a function, a closure, a `defer` or a suite's setup.",
    ),
    (
        "E2007",
        "fuzz-outside-test-body",
        "`testing.fuzz` is called outside a test's own body: in a function, a closure, a `defer` or a suite's setup.",
    ),
    (
        "E2101",
        "invalid-derive-target",
        "What `derive` names is not a nominal type of this module, or its binders differ.",
    ),
    ("E2102", "missing-derive-provider", "No provider is declared for the trait `derive` asks for."),
    (
        "E2103",
        "invalid-derive-request",
        "`derive` repeats a trait, names something that is not one, or asks what its provider does not do.",
    ),
    ("E2104", "derive-expansion-failed", "The provider rejected the declaration, with its own diagnostics."),
    (
        "E2105",
        "invalid-generated-source",
        "What a provider or generator wrote is not valid Tondo, or goes beyond what it may write.",
    ),
    (
        "E2106",
        "generator-contract-violation",
        "A generator failed, or left out, added or wrote outside its declared outputs.",
    ),
    ("E2107", "generator-resource-limit", "A provider or generator ran out of its declared steps, memory or output."),
    ("E2108", "meta-capability-denied", "Code of the `meta` profile uses an operation that profile does not have."),
    ("E2109", "generation-dependency-cycle", "Generated code depends on what the same round would generate."),
    (
        "E2110",
        "invalid-reflection",
        "A literal path or method of `std.reflect` does not exist or is not visible, or `reflect.convert` joins incompatible shapes.",
    ),
    ("W1001", "unused-import", "An import nothing uses."),
    ("W1002", "unused-binding", "A binding never read or moved."),
    (
        "W1003",
        "unused-parameter",
        "A named parameter a body never uses; `_` before its name says it is meant. A trait's default bodies are exempt, and a parameter that only gives its caller's `T`.",
    ),
    ("W1004", "naming-convention", "A name that does not follow the convention of its kind."),
    ("W1005", "confusable-identifier", "Two names in one scope that look the same."),
    ("W1006", "unreachable-code", "A statement or expression that can never run."),
    ("W1007", "redundant-conversion", "A conversion to the type the value already has."),
    ("W1008", "known-nan-comparison", "A comparison with a constant NaN, which is never true."),
    ("W1009", "avoidable-cow-copy", "A copy of a shared collection that a local loan would avoid."),
    ("W1010", "incomplete-public-documentation", "Public documentation leaves out a contract it must state."),
    ("W1011", "duplicate-set-entry", "A set literal repeats a constant entry."),
    (
        "W1012",
        "converted-field-missing",
        "`reflect.convert` fills with `none` an optional field the source does not have.",
    ),
    ("W1013", "serial-spawn-in-loop", "A `spawn` whose `Join` nobody takes, in a loop: each turn waits for its task."),
    (
        "W1014",
        "unused-negation",
        "A statement that is a negative value nobody uses, as a subtraction split before its `-`.",
    ),
    ("W1015", "deprecated", "A use of a declaration marked `@deprecated`, which says what to use instead."),
    (
        "W1016",
        "lost-update",
        "A cell of `std.sync` written from what was read of it earlier: another task can change it in between, and \
         that change is lost. Read and write it in one `update`, or with `compareExchange`.",
    ),
    (
        "W1017",
        "lock-in-defer",
        "A lock taken in a `defer`: in a cancelled task a `defer` does what needs no wait, so if another task holds \
         the lock it ends there and what it does is lost. An `Atomic` of a text, a struct or another type that is no \
         integer of up to 64 bits, `Bool` or `Char` takes a lock too. Use an `Atomic` of one of those, send to a \
         channel with room, or take the lock in a `within`.",
    ),
    (
        "W1018",
        "unused-result",
        "A call whose result nothing uses, and that does nothing else: a `String` it made, a method of the language \
         that only reads, or a function that only computes. A function that gives a text, as `cli.markup`, writes \
         nothing by itself. Use it, write it with `console.println(...)`, or discard it with `_ = ...`. A \
         benchmark's `String` is its answer: hold it with `assert(testing.bench(\"trim\", () => text.trim()) == \
         \"words\")`.",
    ),
    (
        "W1019",
        "unused-allow",
        "A `// tondo: allow` comment for a warning its line does not give: the reason for it has gone.",
    ),
    (
        "W1020",
        "unknown-model-step",
        "A `model.mark`, `model.weak` or `model.strong` names a step no model of the program has: the name was written wrong, or changed on one side only.",
    ),
    (
        "W1021",
        "needless-some",
        "`some(value)` where a `T?` is expected and the value is a `T`: the value alone becomes one by itself, as \
         `limit: 3` for `limit: some(3)`. The fix writes it alone.",
    ),
    (
        "W1022",
        "foreign-interpolation",
        "A text literal holds another language's interpolation, `$name` with `name` a binding there, which \
         Tondo writes as it is: it interpolates `{name}`. The fix writes that. `${expr}` of a value that is not \
         a number writes a `$` and then the value, as `\"hi ${name}\"` gives `hi $Ada`; the fix takes the `$` \
         away. `\"${amount}\"` with a number is a dollar and the value, as a price is written, and says nothing.",
    ),
    (
        "W1023",
        "array-searched-while-grown",
        "With `--performance`: `contains` or `in` on an array that the same loop pushes to, as a loop that \
         keeps the elements it has not seen yet does: each turn looks at more of it, so the loop takes time \
         that grows as the square of its turns. A `Set` beside the array finds one at once: \
         `var keptSet = kept.toSet()` before the loop, `keptSet.contains(...)`, and `keptSet.insert(...)` \
         with each push.",
    ),
    (
        "W1024",
        "array-front-every-turn",
        "With `--performance`: `removeAt(0)` on an array in a loop, which moves every other element on every \
         turn. A `Deque` takes its first at once, with `popFront()`; or find where to cut once and take a \
         `slice`.",
    ),
    (
        "W1025",
        "pattern-compiled-every-call",
        "With `--performance`: `regex.Regex.compile` of a written pattern in a loop, a closure or a function \
         other than `main`, which compiles it every time that code runs. A context's field compiles it once, \
         when first read: `context Patterns = { words: regex.Regex = regex.Regex.compile(r\"\\w+\")? }`.",
    ),
    (
        "W1026",
        "spawn-waited-at-once",
        "`_ = spawn ...` or `let _ = spawn ...`: the `Join` is dropped at once, so the task is waited for right there, as a call would \
         be. To run it beside the rest, keep its `Join`, `let job = spawn ...`, and wait for it where it should end.",
    ),
    (
        "W1027",
        "nested-within",
        "A `within` whose block is only another `within` of the other kind, a deadline and a limit of tasks: one `within` takes both, `within time.seconds(5), tasks.limit(8) { ... }`, which its repair writes.",
    ),
    ("P0001", "bounds", "An index or bound outside the range allowed."),
    ("P0002", "zero-slice-step", "A slice with a step of zero."),
    ("P0003", "integer-division-by-zero", "An integer division or remainder by zero."),
    ("P0004", "overlapping-borrow", "A check while running finds loans that overlap."),
    ("P0005", "checked-overflow", "Integer arithmetic beyond what its type holds."),
    ("P0006", "array-shape-mismatch", "An operation on whole arrays gets arrays of different lengths."),
    ("P0007", "assertion-failed", "`assert` got `false`."),
    ("P0008", "explicit-panic", "A call of `panic`."),
    ("P0010", "invalid-shift-count", "A shift by a negative count, or by the width of the value or more."),
    ("P0011", "invalid-repeat-count", "`Array.repeat` with a negative count."),
    ("P0012", "closed-channel", "`send` on a closed channel."),
    ("P0013", "deadlock", "Every task waits, none can go on, and nothing from C can wake them."),
    ("P0014", "reentrant-lock", "A task takes again a lock of `std.sync` it holds."),
    (
        "P0015",
        "invalid-environment-name",
        "An environment variable's name is empty or has `=` or a NUL, or its value has a NUL.",
    ),
    ("P0016", "nul-in-c-string", "A text with a zero byte inside goes to C as an `ffi.CString`."),
    ("P0017", "invalid-panic-code", "The computed `code` of `panic` is not a code of the program's own."),
    ("P0018", "negative-exponent", "`pow` of an integer, or one of its variants, gets a negative exponent."),
    ("P0019", "lock-order", "Locks taken in orders that can deadlock, under `tondo test --lock-order`."),
    (
        "P0020",
        "scheduler-rule",
        "Under `TONDO_CHECK_SCHEDULER`, the runtime's scheduler broke a rule it promises: a task ready while a worker sleeps or waits for the network's events, a worker held with none beside it, workers past twice their number, a worker held in a call of C with none in its place, workers fewer than their number, workers more than their number for good, a retirement owed while a worker the runtime added, or every worker, sleeps or waits for the network's events, the monitor not looking beside a woken task, or a domain marked as sought while every worker sleeps. The runtime's fault, not the program's: no `recover` takes it.",
    ),
    ("P2001", "test-skip-during-cleanup", "`testing.skip` while a cleanup, an unwind or a teardown runs."),
    ("P2002", "test-tag-conflict", "`testing.tags` changes the value a key already has in the same test."),
    (
        "P2003",
        "test-virtual-time-deadlock",
        "Virtual time stands still: every task waits, and no timer or event can move it.",
    ),
    ("P2004", "overlapping-test-virtual-time", "A test keeps more than one domain of virtual time at once."),
    ("P2005", "test-virtual-time-range", "Virtual time moves back, or beyond what its clock holds."),
    (
        "P2006",
        "test-artifact-conflict",
        "An attachment's name or media type is invalid, or its name repeats in the same attempt.",
    ),
    ("P2007", "test-snapshot-mismatch", "A snapshot is missing or differs, outside `--update-snapshots`."),
    ("P2008", "test-snapshot-conflict", "A snapshot's name is invalid, or repeats in the same attempt."),
    (
        "P2009",
        "test-bench-conflict",
        "A benchmark's name is empty or has a control character, or repeats in the same test.",
    ),
    (
        "P2010",
        "test-fuzz-conflict",
        "A call of `testing.fuzz` has a name that is empty or has a control character, or repeats in the same test.",
    ),
    (
        "P2011",
        "test-fuzz-input-invalid",
        "An input of the fuzz store is not JSON, or does not read as the type of the call that runs it.",
    ),
];

/// What a code is: its name, its kind, what it reports, and the examples
/// of the guide that give it, each the text before it and its code: those
/// of `pitfalls` first, the mistakes most often made, then the others in
/// the order of the guide's topics.
pub fn explain(code: &str) -> Option<serde_json::Value> {
    let code = code.trim().to_uppercase();
    let &(_, name, summary) = CODES.iter().find(|(c, ..)| *c == code)?;
    let kind = match code.as_bytes()[0] {
        b'E' => "error",
        b'W' => "warning",
        _ => "panic",
    };
    let mut examples = Vec::new();
    let pitfalls = crate::guide::TOPICS.iter().filter(|(topic, _)| *topic == "pitfalls");
    for &(topic, text) in pitfalls.chain(crate::guide::TOPICS.iter().filter(|(topic, _)| *topic != "pitfalls")) {
        let fence = format!("```tondo error {code}");
        let mut rest = text;
        while let Some(at) = rest.find(&fence) {
            // The paragraph before the example says what to write instead.
            let before = rest[..at].trim_end();
            let said = before.rsplit("\n\n").next().unwrap_or(before).trim();
            let said = if said.starts_with("```") { "" } else { said };
            let body = &rest[at + fence.len()..];
            let body = body.strip_prefix('\n').unwrap_or(body);
            let end = body.find("```").unwrap_or(body.len());
            examples.push(serde_json::json!({ "topic": topic, "text": said, "code": &body[..end] }));
            rest = &body[end..];
        }
    }
    Some(serde_json::json!({ "code": code, "name": name, "kind": kind, "summary": summary, "examples": examples }))
}

/// `explain` for people.
pub fn text(explained: &serde_json::Value) -> String {
    let get = |key: &str| explained[key].as_str().unwrap_or_default();
    let mut out = format!("{} {} ({})\n\n{}\n", get("code"), get("name"), get("kind"), get("summary"));
    for example in explained["examples"].as_array().into_iter().flatten() {
        out.push_str(&format!("\nFrom `tondo guide {}`:\n", example["topic"].as_str().unwrap_or_default()));
        if let Some(text) = example["text"].as_str().filter(|t| !t.is_empty()) {
            out.push_str(&format!("\n{text}\n"));
        }
        out.push('\n');
        for line in example["code"].as_str().unwrap_or_default().lines() {
            out.push_str(&format!("    {line}\n"));
        }
    }
    let advice = match get("kind") {
        "panic" => {
            "\nA panic says where it happened and the stack of calls; under `tondo debug` it stops there. \
             `recover { ... }` stops it, unless it is a deadlock, the scheduler's (`P0020`) or the test runner's; \
             `TONDO_PANIC_FORMAT=json` writes it as JSON (`tondo guide errors`).\n"
        }
        _ => {
            "\nThe diagnostic itself says what to write; `tondo check --json` gives its repairs as data, and `tondo fix` applies the safe ones.\n"
        }
    };
    out.push_str(advice);
    out
}
