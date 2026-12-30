# Databases

`std.sql` speaks to SQLite, PostgreSQL and MySQL through one API. A query
is a string literal where a `sql.Query` is expected: each `{value}` in it is
a parameter, never text, so it cannot be injected. Rows read into the
program's types.

```tondo
import std.console
import std.fs
import std.sql

pub type User = { id: Int, name: String, email: String?, createdAt: String }

fn main(): !sql.SqlError {
    var db = sql.open("sqlite:app.db")?
    db.migrate(fs.disk("migrations"))?
    let name = "Ada"
    _ = db.execute("INSERT INTO users (name, email) VALUES ({name}, {"ada@example.com"})")?
    let ids = [1, 2, 3]
    for user in db.query[User]("SELECT * FROM users WHERE id IN {ids} ORDER BY id")? {
        console.println("{user.id} {user.name}")
    }
    let count = db.queryOne[Int]("SELECT count(*) FROM users")?
    let found = db.queryOne[User?]("SELECT * FROM users WHERE name = {name}")?
    console.println("{count} {found.isSome()}")
}
```

- `sql.open(url, connections: 10)` opens a pool that tasks share:
  `sqlite:app.db`, `sqlite::memory:`, `postgres://user:secret@host/name`,
  `mysql://user:secret@host/name`. One connection opens at once, so a
  wrong URL fails there. A server has ten seconds to open each connection,
  TLS and authentication included; then the call that needed it fails with
  `ErrorKind.Connection`, "the operation timed out". For less, open under a
  `within`. Only the hash of a password by SCRAM goes on past it: a server may
  ask for up to 10,000,000 iterations, some two seconds. If SQLite loses the
  only connection to a database in memory, later operations fail with
  `ErrorKind.Connection`. Open a new database.
- `execute` gives a `sql.Done` (`affected`, `lastId`); `query[T]` the rows;
  `queryOne[T]` the first, `none` without one for a `T?`, else
  `ErrorKind.NoRows`. A record reads its fields from columns of the same
  name, without case or `_` (`created_at` is `createdAt`); a JSON column
  reads into a record or a list; one column reads as a value.
- A date with its time reads into a `time.DateTime` from 1678 to 2261, the
  years it holds. Another, as a `9999-12-31` that stands for no end, is
  `ErrorKind.Decode` there: read it into a `String`, as
  `9999-12-31T00:00:00Z`. PostgreSQL's years before 1 and after 9999, and its
  `infinity`, are the text that PostgreSQL writes.
- `rows[T]` gives them one at a time, as they come, without holding the
  result: for one that is large, slow or read only in part.
  `for row in db.rows[User]("SELECT * FROM users")? { let user = row? }`:
  an error after the first row is the last element, and `break` or
  `return` closes the query and loses the error of that. A server may refuse
  a write only as it commits, after its rows: read them to the end to know.
  The loop holds its connection to its end, and
  a statement inside it takes a second one. With a pool of one, as
  `sqlite::memory:` or `connections: 1`, that statement waits for good: give
  the pool more, or loop over `query`, which holds none. Where nothing else
  runs the program ends with `P0013`; elsewhere a dump shows a task in
  `sql.Pool.waitForConnection`, and one in `sql.Database.reader` for each
  open `rows`. Inside a `transaction` such a statement is an error.
  MySQL makes the whole result in the server before the first row; the
  program still holds only a part of it.
  Middleware sees one `sql.Operation.Rows`, whose `next` lasts as long as
  the loop and gives no rows.
- Drivers and middleware see `sql.Operation.QueryOne` for `queryOne`.
  Keep the first row and read the rest through to the end so a later
  error reaches the caller. Use `query` if middleware needs every row.
  The driver leaves the SQL unchanged. Include a limit in the query
  yourself when you want the server to stop after one row.
- In SQLite, `affected` and `lastId` belong to the last statement of a
  batch, even when it changes the schema. Use a query with `RETURNING`
  when you need the key of a particular row.
- `{array}` is the list `(?, ?, ?)` of its elements, for `IN`; `{query}`
  splices a `sql.Query` in, so `let wanted: sql.Query = "id > {1}"` builds
  a condition. `sql.identifier(table)` quotes a name; `sql.raw(text)` is
  SQL made at run time, with no parameters. A `String` is not a query.
- Errors have a kind: `Unique`, `ForeignKey`, `NotNull`, `Check`,
  `Conflict`, `Syntax`, `Timeout`, `Connection`, `NoRows`, `Decode`, with
  the database's `code` and the `constraint` it names. `Syntax` is also
  an unknown table, column or function, in the three databases. The
  `message` may quote a piece of the statement or of a value: log it, and
  do not send it to whoever made the request.
- Tests that share a database open it once per worker in a `suite`'s
  setup, a disposable one, and keep each test's writes apart (`tondo guide
  testing`).

```tondo
import std.sql

fn transfer(db: sql.Database, from: Int, to: Int, amount: Int): !sql.SqlError {
    db.transaction((tx): Unit ! sql.SqlError {
        _ = tx.execute("UPDATE accounts SET balance = balance - {amount} WHERE id = {from}")?
        _ = tx.execute("UPDATE accounts SET balance = balance + {amount} WHERE id = {to}")?
    })?
}
```

- Pass `tx` to functions that take a `Database`, including in child tasks.
  When the closure ends, the transaction waits for calls already started,
  through their middleware and the reading of their rows.
  A later call with a saved `tx` or middleware `next` fails with
  `ErrorKind.Other`, "transaction expired". A nested transaction is a
  savepoint. Finish other calls on the parent before opening one and use
  the inner database until it ends.
- Success commits. Failure, cancellation, a deadline or a panic starts a
  rollback with five seconds of its own. If a commit is uncertain, check
  the result before trying again. The pool discards that connection. In
  PostgreSQL a statement that failed spoils its transaction, so committing
  after catching the error fails and leaves nothing: catch it around a
  nested transaction instead. If
  an in-memory SQLite database loses its only connection, open a new
  database. The old handle keeps reporting `ErrorKind.Connection`.
- A cancel or a deadline stops a statement that SQLite is running, and the
  connection goes on. What a write had done is undone. In a text of
  several statements, those that ended stay, unless a transaction holds
  them: one that the text began is rolled back, and so is all of the one
  around a write that is stopped. In a `defer`, only a `within` inside it
  stops a statement. The wait for another connection's lock, of up to five
  seconds, stops too, and the transaction goes on. A write cut there may
  have been done, as any that ends as its deadline comes. With `--schedules`,
  when recording and on replay, only a lock wait can be interrupted.
- In PostgreSQL and MySQL, cancelling a statement or reaching its deadline
  drops the connection, even between rows that never pause. The driver
  spends up to one extra second asking the server to stop the statement
  from a second connection. MySQL can close the original connection only
  if its number and the attribute sent at login match. If the server
  cannot identify the connection or does not respond, the statement may
  keep running. Check whether a write took effect before retrying it.
  Leaving a loop over `rows` gives the driver up to five seconds to drain
  the remaining rows. If it succeeds, the pool keeps the connection.
- The database can end the transaction before the closure does: SQLite
  with `OR ROLLBACK`, a trigger's `RAISE(ROLLBACK, ...)` or a write stopped
  by a `within` in the closure, inside a nested transaction too, MySQL on a
  deadlock and on a definition (`CREATE`, `ALTER`, `DROP`), which commits
  there, and all three on a `COMMIT` or a `ROLLBACK` in the closure. Its
  later statements and the transaction then fail with `ErrorKind.Other` and
  a message that names the statement. Pass a deadlock on, whose kind is
  `Conflict`, and run the whole transaction again.
- Do not write `BEGIN` or `START TRANSACTION` in the closure: MySQL commits
  what came before it, and no error says so. Use `tx.transaction(...)`.
- Outside `transaction`, the next statement may run on another connection of
  the pool, so do not write `BEGIN`, the work and `COMMIT` as calls of their
  own: a statement that ends well and leaves a transaction open is rolled
  back and fails with `ErrorKind.Other`. Write `db.transaction(...)`. A text
  with its `BEGIN` and its `COMMIT` in it runs, and is rolled back if it
  fails between them. To begin another way, as with `BEGIN IMMEDIATE` in
  SQLite, change the text of `Operation.Begin` in a middleware. A deadline or
  cancellation can end that wait for a lock before the transaction starts.
  A commit, a rollback and a savepoint run to completion. Of the other
  statements that `transaction` writes, a middleware may only add comments:
  another text is not sent, and the transaction is undone. MySQL with
  `autocommit` off opens a transaction at each statement, and nothing
  refuses those.
- If middleware fails after a confirmed commit, the error keeps its kind
  and says that the transaction was committed. Do not retry it.
- `migrate(files)` applies the `.sql` files of a tree in the order of
  their names, each once, whole and in a transaction, and fails if one
  applied before changed: add a new file instead. `embed.files("migrations")`
  keeps them in the executable.
- A migration that commits by itself, with a definition in MySQL or a
  `COMMIT` of its own, is not all or nothing: if it fails half way, part of
  it stays and the error says so, and if the process ends before it is
  recorded, it runs again. Write one so that it can run twice (`CREATE TABLE
  IF NOT EXISTS`), with one definition in each file in MySQL.
- `db.use((statement, next) { ... })` wraps every statement, as
  `App.use` wraps requests: time it, trace it, log it, change it. It ends
  with `outcome?`:

```tondo
import std.log
import std.sql
import std.time

fn traced(db: sql.Database): sql.Database {
    let logger = log.current()
    var wrapped = db
    wrapped.use((statement, next) {
        let started = time.now()
        let outcome = next(statement)
        let took = "{started.elapsed().milliseconds()}"
        logger.info("sql", ["system": statement.system, "text": statement.text, "ms": took])
        outcome?
    })
    wrapped
}
```

- TLS: `?sslmode=require` (`ssl-mode=required` in MySQL) insists on it;
  the default uses it when the server offers it, except on this machine;
  `disable` (`disabled`) never. TLS always verifies the server: give its
  authority as `sslrootcert=path` (`ssl-ca`), which with no mode in the URL
  insists on TLS too, also on this machine. Without TLS the password goes to
  no other machine, neither in clear nor sealed with a key that the server
  sends: a server that asks for it so is `ErrorKind.Connection`, unless the URL
  says `disable`, for a network you trust. A MySQL without TLS opens without
  that while its cache knows the account, and refuses after `FLUSH PRIVILEGES`
  or a restart: write `ssl-mode=disabled`, or turn TLS on, from the start.
  PostgreSQL authenticates with SCRAM, MD5 or a password; MySQL with
  `caching_sha2_password` or `mysql_native_password`.
- A driver for another database is a `sql.Driver`: `sql.open(url, driver:
  oracle.driver())`.
