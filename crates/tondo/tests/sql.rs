//! `std.sql` (14.37 of the standard library) against PostgreSQL and MySQL,
//! when `TONDO_TEST_POSTGRES` and `TONDO_TEST_MYSQL` give their URLs, as CI
//! does on Linux; SQLite is a case of `tests/cases`.

mod common;

use std::path::Path;

const PROGRAM: &str = r#"
import std.console
import std.env
import std.fs
import std.math
import std.sql
import std.sync

pub type Prefs = {
    theme: String
    tags: Array[String]
}

pub type User = {
    id: Int
    name: String
    email: String?
    prefs: Prefs?
    balance: math.Decimal?
    avatar: Array[Byte]?
    active: Bool
}

fn count(db: sql.Database): Int ! sql.SqlError {
    db.queryOne[Int]("SELECT count(*) FROM users")?
}

fn plus(db: sql.Database, index: Int): Int {
    db.queryOne[Int]("SELECT {index} + 1") ?? 0
}

// A function can report the same SQLSTATE as a plan invalidation.
// The session-local sequence counts calls even when the query fails.
fn plans(url: String): !sql.SqlError {
    for single in [false, true] {
        let db = sql.open(url, connections: 1)?
        defer db.close()
        _ = db.execute("CREATE TEMP SEQUENCE s")?
        _ = db.execute("CREATE FUNCTION pg_temp.f() RETURNS integer LANGUAGE plpgsql VOLATILE AS $$ DECLARE n integer := nextval('s'); BEGIN IF n = 4 THEN RAISE EXCEPTION 'late' USING ERRCODE = '0A000'; END IF; RETURN n; END; $$")?
        let text = sql.raw("SELECT pg_temp.f() FROM generate_series(1,2)")
        if single {
            assert(db.queryOne[Int](text)? == 1)
            match db.queryOne[Int](text) {
                ok(_) => panic("retried a late queryOne error")
                err(error) => assert(error.code == "0A000" and error.message == "late", "{error}")
            }
        } else {
            assert(db.query[Int](text)? == [1, 2])
            match db.query[Int](text) {
                ok(_) => panic("retried a late query error")
                err(error) => assert(error.code == "0A000" and error.message == "late", "{error}")
            }
        }
        assert(db.queryOne[Int]("SELECT last_value FROM s")? == 4)
    }

    // Replacing the first of two plans must leave the second name alone.
    let db = sql.open(url, connections: 1)?
    defer db.close()
    _ = db.execute("CREATE TEMP TABLE t(v integer); INSERT INTO t VALUES(1)")?
    let text = sql.raw("SELECT * FROM t")
    assert(db.queryOne[Int](text)? == 1)
    assert(db.queryOne[Int]("SELECT 42")? == 42)
    _ = db.execute("ALTER TABLE t ALTER COLUMN v TYPE bigint")?
    assert(db.queryOne[Int](text)? == 1)
    assert(db.queryOne[Int]("SELECT 42")? == 42)
}

fn main(): !sql.SqlError {
    let url = env.get("DATABASE_URL") ?? ""
    let postgres = url.startsWith("postgres")
    if postgres {
        plans(url)?
    }
    var db = sql.open(url, connections: 4)?
    let nothing: Array[String] = []
    let seen = sync.Mutex(nothing)
    db.use((statement, next) {
        seen.update((all) { all.push("{statement.operation}") })
        let outcome = next(statement)?
        if statement.operation == sql.Operation.QueryOne {
            assert(outcome.rows.length() <= 1)
        }
        outcome
    })
    assert(db.queryOne[Int]("SELECT 1 AS n UNION ALL SELECT 2")? == 1)
    assert(db.queryOne[Int]("SELECT {3} AS n UNION ALL SELECT {4}")? == 3)
    let late = if postgres {
        db.queryOne[Int]("SELECT 10 / (2-i) AS n FROM generate_series(1,2) AS t(i)")
    } else {
        db.queryOne[Int]("SELECT 1 AS n UNION ALL SELECT (SELECT 1 UNION ALL SELECT 2)")
    }
    assert(late.isErr())
    assert(db.query[Int]("SELECT 1 AS n UNION ALL SELECT 2")?.length() == 2)
    _ = db.execute("DROP TABLE IF EXISTS users, tondo_migrations")?
    let table = if postgres {
        "CREATE TABLE users (id BIGSERIAL PRIMARY KEY, name TEXT NOT NULL, email TEXT UNIQUE, prefs JSONB, balance NUMERIC(12, 2), avatar BYTEA, active BOOLEAN NOT NULL DEFAULT TRUE, CONSTRAINT positive CHECK (balance >= 0));"
    } else {
        "CREATE TABLE users (id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(100) NOT NULL, email VARCHAR(100) UNIQUE, prefs JSON, balance DECIMAL(12, 2), avatar BLOB, active BOOLEAN NOT NULL DEFAULT TRUE, CONSTRAINT positive CHECK (balance >= 0));"
    }
    let migrations = fs.memory()
    _ = migrations.writeText("001_users.sql", "{table}\nCREATE INDEX users_name ON users (name);\n")
    db.migrate(migrations)?
    db.migrate(migrations)?
    console.println("{db.query[String]("SELECT name FROM tondo_migrations")?}")

    let name = "ada'; DROP TABLE users; --"
    let balance: math.Decimal = 12.34
    let avatar = [Byte(1u8), Byte(255u8)]
    _ = db.execute("INSERT INTO users (name, email, balance, avatar) VALUES ({name}, {"ada@example.com"}, {balance}, {avatar})")?
    let prefs = "{{\"theme\": \"dark\", \"tags\": [\"x\", \"y\"]}}"
    let done = db.execute("INSERT INTO users (name, prefs, active) VALUES ({"bo"}, {prefs}, {false})")?
    console.println("{done.affected}")
    for user in db.query[User]("SELECT * FROM users ORDER BY id")? {
        console.println("{user.id} {user.name} {user.email} {user.prefs.map((p) { p.tags })} {user.balance} {user.avatar} {user.active}")
    }
    let ids = [1, 2, 9]
    let wanted: sql.Query = "id > {1}"
    console.println(
        "{db.query[String]("SELECT name FROM users WHERE id IN {ids} ORDER BY id")?.length()} {db.query[String]("SELECT name FROM {sql.identifier("users")} WHERE {wanted}")?}",
    )
    console.println("{db.queryOne[String?]("SELECT name FROM users WHERE id = {9}")?} {db.queryOne[Float]("SELECT {1.5} * 2.0")?}")

    let failures: Array[sql.Query] = [
        "INSERT INTO users (name, email) VALUES ({"cy"}, {"ada@example.com"})",
        "INSERT INTO users (email) VALUES ({"x@example.com"})",
        "UPDATE users SET balance = {-1} WHERE id = {1}",
        "SELEC 1",
        "SELECT * FROM missing",
        "SELECT missing FROM users",
        "SELECT missing(1)",
    ]
    for query in failures {
        match db.execute(query) {
            ok(_) => console.println("ran")
            err(error) => console.println("{error.kind == sql.ErrorKind.Unique} {error.kind == sql.ErrorKind.NotNull} {error.kind == sql.ErrorKind.Check} {error.kind == sql.ErrorKind.Syntax} {error.code.isSome()}")
        }
    }
    match db.queryOne[String]("SELECT name FROM users WHERE id = {9}") {
        ok(_) => console.println("found")
        err(error) => console.println("{error.kind == sql.ErrorKind.NoRows}")
    }

    seen.set(nothing)
    let total = db.transaction((tx): Int ! sql.SqlError {
        _ = tx.execute("UPDATE users SET name = {"ada"} WHERE id = {1}")?
        let inner = tx.transaction((nested): Unit ! sql.SqlError {
            _ = nested.execute("DELETE FROM users WHERE id = {2}")?
            fail sql.SqlError.of(sql.ErrorKind.Other, "not this one")
        })
        console.println("{inner.isErr()}")
        count(tx)?
    })?
    console.println("{total} {seen.get()}")
    let crashed = recover {
        db.transaction((tx): Unit ! sql.SqlError {
            _ = tx.execute("DELETE FROM users")?
            panic("boom")
        })
    }
    console.println("{crashed.isErr()} {count(db)?} {db.queryOne[String]("SELECT name FROM users WHERE id = {1}")?}")

    if postgres {
        // The server answers ROLLBACK to a COMMIT after an error the
        // callback handled, which is no error of the protocol.
        let spoiled = db.transaction((tx): !sql.SqlError {
            _ = tx.execute("DELETE FROM users")?
            assert(tx.execute("SELEC 1").isErr())
        })
        match spoiled {
            ok(_) => panic("a rolled back transaction succeeded")
            err(error) => assert(error.kind == sql.ErrorKind.Other and error.message.contains("rolled"), "{error}")
        }
        assert(count(db)? == 2)
    }

    var group = Group[Int]()
    for index in 0..20 {
        group.add(spawn plus(db, index))
    }
    var sum = 0
    for value in group.wait() {
        sum += value
    }
    console.println("{sum}")
    db.close()
}
"#;

const EXPECTED: &str = "[001_users.sql]
1
1 ada'; DROP TABLE users; -- some(ada@example.com) none some(12.34) some([1, 255]) true
2 bo none some([x, y]) none none false
2 [bo]
none 3.0
true false false false true
false true false false true
false false true false true
false false false true true
false false false true true
false false false true true
false false false true true
true
true
2 [begin, execute, begin, execute, rollback, rollback, queryOne, commit]
true 2 ada
210
";

/// What a real server does to the transaction of a callback: each text that
/// ends it, and what stays of the rows before it, then the migrations that
/// end theirs.
const ENDS: &str = r#"
import std.env
import std.fs
import std.sql

fn over[T](result: T ! sql.SqlError, cause: String) {
    match result {
        ok(_) => panic("went on without a transaction after {cause}")
        err(error) => {
            assert(error.kind == sql.ErrorKind.Other, "{error}")
            assert(error.message.contains("already ended the transaction, in `{cause}`"), "{error}")
        }
    }
}

fn values(db: sql.Database): Array[Int] ! sql.SqlError {
    db.query[Int]("SELECT v FROM ends ORDER BY v")?
}

fn ends(db: sql.Database, text: String, stays: Array[Int]): !sql.SqlError {
    for goesOn in [false, true] {
        _ = db.execute("DELETE FROM ends")?
        let result = db.transaction((tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO ends VALUES (1)")?
            _ = tx.execute(sql.raw(text))
            if goesOn {
                over(tx.execute("INSERT INTO ends VALUES (9)"), text)
            }
        })
        over(result, text)
        assert(values(db)? == stays, "{text}: {values(db)?}")
        db.transaction((tx): !sql.SqlError { _ = tx.execute("INSERT INTO ends VALUES (5)")? })?
        assert(values(db)?.contains(5))
    }
}

// Each holds a row and asks for the other's. The server undoes one of them.
fn crosses(db: sql.Database, mine: Int, other: Int, holds: Sender[Unit], held: Receiver[Unit]): Bool {
    let result = db.transaction((tx): !sql.SqlError {
        _ = tx.execute("UPDATE ends SET w = {mine} WHERE v = {mine}")?
        holds.close()
        _ = held.receive()
        let failed = tx.execute("UPDATE ends SET w = {mine} WHERE v = {other}").isErr()
        let after = tx.execute("INSERT INTO ends VALUES ({mine + 100}, 0)")
        assert(failed == after.isErr())
    })
    match result {
        ok(_) => true
        err(error) => {
            assert(error.message.contains("already ended the transaction, in `UPDATE ends"), "{error}")
            assert(not error.message.contains("run it outside"), "{error}")
            false
        }
    }
}

fn deadlock(db: sql.Database): !sql.SqlError {
    _ = db.execute("DROP TABLE ends; CREATE TABLE ends (v INT PRIMARY KEY, w INT)")?
    _ = db.execute("INSERT INTO ends VALUES (1, 0), (2, 0)")?
    let (firstHolds, firstHeld) = channel[Unit](1)
    let (secondHolds, secondHeld) = channel[Unit](1)
    let first = spawn crosses(db, 1, 2, firstHolds, secondHeld)
    let second = crosses(db, 2, 1, secondHolds, firstHeld)
    let won = first.wait()
    assert(won != second)
    assert(values(db)? == [1, 2, if won { 101 } else { 102 }])
}

fn main(): !sql.SqlError {
    let url = env.get("DATABASE_URL") ?? ""
    let postgres = url.startsWith("postgres")
    let db = sql.open(url, connections: 2)?
    _ = db.execute("DROP TABLE IF EXISTS ends, defs, more, tondo_migrations")?
    _ = db.execute("CREATE TABLE ends (v INT PRIMARY KEY)")?
    ends(db, "COMMIT", [1])?
    ends(db, "ROLLBACK", [])?
    ends(db, "COMMIT; BEGIN", [1])?
    ends(db, "ROLLBACK; START TRANSACTION", [])?
    ends(db, "COMMIT; INSERT INTO ends VALUES (1)", [1])?
    if postgres {
        ends(db, "COMMIT AND CHAIN", [1])?
    } else {
        ends(db, "CREATE TABLE IF NOT EXISTS defs (v INT)", [1])?
        ends(db, "CREATE TABLE ends (v INT)", [1])?
        _ = db.execute("DROP TABLE defs")?
    }
    _ = db.execute("DELETE FROM ends")?
    db.transaction((tx): !sql.SqlError {
        _ = tx.execute("INSERT INTO ends VALUES (1) /* COMMIT; BEGIN */")?
        assert(tx.queryOne[String]("SELECT 'COMMIT; BEGIN'")? == "COMMIT; BEGIN")
        _ = tx.execute("SAVEPOINT mine; INSERT INTO ends VALUES (2); ROLLBACK TO SAVEPOINT mine")?
        if postgres {
            // A BEGIN that begins nothing, after the rollback of a savepoint.
            _ = tx.execute("ROLLBACK TO SAVEPOINT mine; BEGIN")?
        } else {
            assert(tx.execute("INSERT INTO ends VALUES (1)").isErr())
        }
        _ = tx.execute("INSERT INTO ends VALUES (3)")?
    })?
    assert(values(db)? == [1, 3])

    let files = fs.memory()
    if postgres {
        _ = files.writeText("1.sql", "CREATE TABLE defs (v INT);\nCOMMIT;")
        _ = files.writeText("2.sql", "COMMIT;\nBEGIN;\nINSERT INTO defs VALUES (1);")
        _ = files.writeText("3.sql", "INSERT INTO defs VALUES (2);\nCOMMIT;\nSELECT 1 / 0;")
    } else {
        _ = files.writeText("1.sql", "CREATE TABLE defs (v INT);\nINSERT INTO defs VALUES (0);")
        _ = files.writeText("2.sql", "DELETE FROM defs;\nINSERT INTO defs VALUES (1);")
        _ = files.writeText("3.sql", "INSERT INTO defs VALUES (2);\nCREATE TABLE more (v INT);\nSELEC 1;")
    }
    _ = files.writeText("4.sql", "INSERT INTO defs VALUES (4);")
    match db.migrate(files) {
        ok(_) => panic("a file that failed was applied")
        err(error) => {
            assert(error.message.startsWith("the migration `3.sql`: "), "{error}")
            assert(error.message.contains("so part of it stays done"), "{error}")
        }
    }
    assert(db.query[String]("SELECT name FROM tondo_migrations ORDER BY name")? == ["1.sql", "2.sql"])
    assert(db.query[Int]("SELECT v FROM defs ORDER BY v")? == [1, 2])
    if not postgres {
        deadlock(db)?
    }
    db.close()
}
"#;

/// A text that fails in a transaction of its own, on a pool of one: who has
/// the connection next finds none open, on the same connection.
const FAILS: &str = r#"
import std.env
import std.sql

fn rows(db: sql.Database): Array[Int] ! sql.SqlError {
    db.query[Int]("SELECT v FROM fails ORDER BY v")?
}

fn unended[T](result: T ! sql.SqlError) {
    match result {
        ok(_) => panic("a text that leaves a transaction open was done")
        err(error) => assert(
            error.kind == sql.ErrorKind.Other and error.message.contains("left a transaction open"),
            "{error}",
        )
    }
}

fn main(): !sql.SqlError {
    let url = env.get("DATABASE_URL") ?? ""
    let postgres = url.startsWith("postgres")
    let db = sql.open(url, connections: 1)?
    let other = sql.open(url, connections: 1)?
    _ = db.execute("DROP TABLE IF EXISTS fails")?
    _ = db.execute("CREATE TABLE fails (v INT PRIMARY KEY)")?
    _ = db.execute("CREATE TEMPORARY TABLE mine (v INT)")?
    var texts: Array[(sql.Query, Array[Int])] = [
        ("BEGIN; INSERT INTO fails VALUES (1); INSERT INTO fails VALUES (1); COMMIT", []),
        ("START TRANSACTION; INSERT INTO fails VALUES (1); SELECT nothing FROM fails; COMMIT", []),
        ("BEGIN; INSERT INTO fails VALUES (1); COMMIT; BEGIN; INSERT INTO fails VALUES (2); INSERT INTO fails VALUES (2)", [1]),
        ("INSERT INTO fails VALUES (NULL)", []),
    ]
    if not postgres {
        // The server gives only the error of what a procedure began.
        _ = db.execute("DROP PROCEDURE IF EXISTS opens")?
        _ = db.execute("CREATE PROCEDURE opens(n INT) BEGIN START TRANSACTION; INSERT INTO fails VALUES (n); INSERT INTO fails VALUES (n); COMMIT; END")?
        texts.push(("CALL opens(1)", []))
        texts.push(("CALL opens({1})", []))
    }
    for (index, (text, stays)) in texts.iter().enumerate() {
        match db.execute(text) {
            ok(_) => panic("text {index} was done")
            err(error) => assert(error.kind != sql.ErrorKind.Connection, "{error}")
        }
        _ = db.execute("INSERT INTO fails VALUES (10)")?
        assert(rows(other)? == stays.concat([10]), "{index}: {rows(other)?}")
        db.transaction((tx): !sql.SqlError { _ = tx.execute("DELETE FROM fails")? })?
        assert(rows(other)? == [], "{index}: {rows(other)?}")
    }
    if not postgres {
        // A text that ends the transaction it is in, and fails in another
        // that a procedure began: the next BEGIN does not commit that one.
        let ending: Array[sql.Query] = ["COMMIT; CALL opens(1)", "CREATE TABLE made (v INT); CALL opens(1)"]
        for text in ending {
            assert(db.transaction((tx): !sql.SqlError { _ = tx.execute(text)? }).isErr())
            db.transaction((tx): !sql.SqlError { _ = tx.execute("INSERT INTO fails VALUES (10)")? })?
            assert(rows(other)? == [10], "{rows(other)?}")
            _ = db.execute("DELETE FROM fails")?
        }
        _ = db.execute("DROP TABLE made")?
    }
    // One left open by a text that did all it was asked is undone too, also
    // when it was a procedure, and the text is refused.
    var leaves: Array[sql.Query] = [
        "BEGIN; INSERT INTO fails VALUES (1)",
        "START TRANSACTION; INSERT INTO fails VALUES (1); COMMIT; BEGIN; DELETE FROM fails",
    ]
    if not postgres {
        _ = db.execute("DROP PROCEDURE IF EXISTS leaves")?
        _ = db.execute("CREATE PROCEDURE leaves(n INT) BEGIN START TRANSACTION; INSERT INTO fails VALUES (n); END")?
        leaves.push("CALL leaves(1)")
        leaves.push("CALL leaves({1})")
    }
    for (index, text) in leaves.iter().enumerate() {
        unended(db.execute(text))
        let stays = if index == 1 { [1] } else { [] }
        assert(rows(other)? == stays, "{index}: {rows(other)?}")
        _ = db.execute("INSERT INTO fails VALUES (10)")?
        assert(rows(other)? == stays.concat([10]), "{index}: {rows(other)?}")
        _ = db.execute("DELETE FROM fails")?
    }
    if postgres {
        // A query is prepared, and its answer says it too.
        unended(db.query[Int]("BEGIN"))
        _ = db.execute("INSERT INTO fails VALUES (10)")?
        assert(rows(other)? == [10])
        _ = db.execute("DELETE FROM fails")?
        // Middleware chooses how `transaction` begins.
        var serial = db
        serial.use((statement, next) {
            let begins = statement.operation == sql.Operation.Begin
            next(if begins { statement with { text: "BEGIN ISOLATION LEVEL SERIALIZABLE" } } else { statement })?
        })
        let level = serial.transaction((tx): String ! sql.SqlError { tx.queryOne[String]("SHOW transaction_isolation")? })?
        assert(level == "serializable", level)
        // A middleware's COMMIT that begins another is refused, unsent.
        var chained = db
        chained.use((statement, next) {
            let commits = statement.operation == sql.Operation.Commit
            next(if commits { statement with { text: "COMMIT AND CHAIN" } } else { statement })?
        })
        match chained.transaction((tx): !sql.SqlError { _ = tx.execute("INSERT INTO fails VALUES (1)")? }) {
            ok(_) => panic("a COMMIT that begins another was sent")
            err(error) => assert(error.kind == sql.ErrorKind.Other and error.message.contains("which was not sent"), "{error}")
        }
        _ = db.execute("INSERT INTO fails VALUES (10)")?
        assert(rows(other)? == [10], "{rows(other)?}")
        _ = db.execute("DELETE FROM fails")?
        // A COPY that waits for its rows is refused, and the connection
        // answers what comes after it.
        let copy: sql.Query = "COPY fails FROM STDIN"
        for outcome in [
            db.execute(copy).map(_ => ()),
            db.query[Int](copy).map(_ => ()),
            match db.rows[Int](copy) {
                ok(read) => read.close()
                err(error) => err(error)
            },
            db.transaction((tx): !sql.SqlError { _ = tx.execute(copy)? }),
        ] {
            match outcome {
                ok(_) => panic("a COPY with no rows was done")
                err(error) => assert(error.message.contains("write them with `INSERT`"), "{error}")
            }
            assert(rows(db)? == [])
        }
    } else {
        // Without autocommit every statement begins one, a query too.
        _ = db.execute("SET autocommit = 0")?
        _ = db.execute("INSERT INTO fails VALUES (1)")?
        assert(rows(db)? == [1] and rows(other)? == [])
        _ = db.execute("COMMIT")?
        assert(rows(db)? == [1] and rows(other)? == [1])
        _ = db.execute("DELETE FROM fails")?
        _ = db.execute("COMMIT")?
        _ = db.execute("SET autocommit = 1")?
        unended(db.execute("BEGIN"))
        // An error that commits says nothing of the transaction: the text
        // after it is undone all the same.
        assert(db.execute("CREATE TABLE fails (v INT)").isErr())
        assert(db.execute("BEGIN; INSERT INTO fails VALUES (2); INSERT INTO fails VALUES (2)").isErr())
        _ = db.execute("INSERT INTO fails VALUES (10)")?
        assert(rows(other)? == [10], "{rows(other)?}")
        _ = db.execute("DELETE FROM fails")?
    }
    assert(db.queryOne[Int]("SELECT count(*) FROM mine")? == 0)
    if not postgres {
        // A distributed one goes in one text. Left open, its connection
        // closes, as MySQL refuses a ROLLBACK there.
        unended(db.execute("XA START 'fails'"))
        _ = db.execute("XA START 'fails'; INSERT INTO fails VALUES (1); XA END 'fails'; XA COMMIT 'fails' ONE PHASE")?
        assert(rows(other)? == [1])
        // So does the end of a transaction that begins another.
        _ = db.execute("SET completion_type = 1")?
        db.transaction((tx): !sql.SqlError { _ = tx.execute("INSERT INTO fails VALUES (2)")? })?
        _ = db.execute("INSERT INTO fails VALUES (3)")?
        assert(rows(other)? == [1, 2, 3], "{rows(other)?}")
    }
    _ = db.execute("DROP TABLE fails")?
    if not postgres {
        _ = db.execute("DROP PROCEDURE opens")?
        _ = db.execute("DROP PROCEDURE leaves")?
    }
    other.close()
    db.close()
}
"#;

/// The waits of a rollback, with a clock that moves only when told. Once
/// `settle` returns, every task waits: a cancellation, or a second, comes
/// after the rollback started to wait for its answer.
const ROLLBACK: &str = r#"
import std.sql
import std.sync
import std.testing
import std.time

type Answers = {
    ack: sync.Semaphore
    complete: sync.Atomic[Bool]
    closed: sync.Atomic[Int]
}

fn driver(server: Answers): sql.Driver {
    sql.Driver {
        system: "recording"
        placeholder: _ => "?"
        identifier: name => name
        place: _ => ("recording", none)
        connect: (_: String): sql.Connection ! sql.SqlError {
            sql.Connection {
                run: (statement): sql.Outcome ! sql.SqlError {
                    if statement.operation == sql.Operation.Rollback {
                        let left = time.remaining() ?? panic("unbounded rollback")
                        assert(left.nanoseconds() > 0, "expired cleanup")
                        _ = server.ack.acquire()
                        server.complete.store(true)
                    }
                    sql.Outcome { columns: [], rows: [], affected: 0, lastId: none }
                }
                close: () {
                    _ = server.closed.add(1)
                }
            }
        }
    }
}

fn answers(): Answers {
    Answers { ack: sync.Semaphore(1), complete: sync.Atomic(false), closed: sync.Atomic(0) }
}

fn failWork(db: sql.Database) {
    _ = db.transaction((_: sql.Database): !sql.SqlError {
        fail sql.SqlError.of(sql.ErrorKind.Other, "stop")
    })
}

fn stop(job: Join[Unit]) {
    job.cancel()
}

test cancelledWhileItWaits {
    let result = testing.withVirtualTime((clock): !sql.SqlError {
        let server = answers()
        let held = server.ack.acquire()
        let db = sql.open("recording:", connections: 1, driver: driver(server))?
        let job = spawn failWork(db)
        clock.settle()
        let stopping = spawn stop(job)
        clock.settle()
        assert(server.closed.load() == 0, "the cancellation cut the rollback")
        held.release()
        stopping.wait()
        assert(server.complete.load())
        assert(server.closed.load() == 0)
    })
    assert(result.isOk())
}

test deadlineInCallback {
    let result = testing.withVirtualTime((_): !sql.SqlError {
        let server = answers()
        let db = sql.open("recording:", connections: 1, driver: driver(server))?
        let entered = sync.Atomic(false)
        let timeout = within time.seconds(1) {
            _ = db.transaction((_: sql.Database): !sql.SqlError {
                entered.store(true)
                time.sleep(time.seconds(2))
            })
        }
        assert(entered.load() and timeout.isErr())
        assert(server.complete.load(), "the rollback got no time of its own")
        assert(server.closed.load() == 0)
        assert(time.remaining().isNone())
    })
    assert(result.isOk())
}

test fiveSecondsAfterAnError {
    let result = testing.withVirtualTime((clock): !sql.SqlError {
        let server = answers()
        let _held = server.ack.acquire()
        let db = sql.open("recording:", connections: 1, driver: driver(server))?
        let job = spawn failWork(db)
        clock.settle()
        clock.advance(time.milliseconds(4999))
        assert(server.closed.load() == 0)
        clock.advance(time.milliseconds(1))
        assert(server.closed.load() == 1)
        job.wait()
    })
    assert(result.isOk())
}
"#;

/// A cancellation that comes before the driver has a boundary. Nothing was
/// sent, so the connection stays, and a transaction that began rolls back.
const BOUNDARY: &str = r#"
import std.sql
import std.sync

type Seen = {
    begun: sync.Atomic[Int]
    ended: sync.Atomic[Int]
    closed: sync.Atomic[Int]
    worked: sync.Atomic[Bool]
}

fn driver(seen: Seen): sql.Driver {
    sql.Driver {
        system: "recording"
        placeholder: _ => "?"
        identifier: name => name
        place: _ => ("recording", none)
        connect: (_: String): sql.Connection ! sql.SqlError {
            sql.Connection {
                run: (statement): sql.Outcome ! sql.SqlError {
                    let begins = statement.operation == sql.Operation.Begin
                    _ = (if begins { seen.begun } else { seen.ended }).add(1)
                    sql.Outcome { columns: [], rows: [], affected: 0, lastId: none }
                }
                close: () {
                    _ = seen.closed.add(1)
                }
            }
        }
    }
}

fn work(db: sql.Database, seen: Seen) {
    _ = db.transaction((_: sql.Database): !sql.SqlError { seen.worked.store(true) })
}

test cancelledBeforeTheDriver {
    let seen = Seen {
        begun: sync.Atomic(0)
        ended: sync.Atomic(0)
        closed: sync.Atomic(0)
        worked: sync.Atomic(false)
    }
    let db = sql.open("recording:", connections: 1, driver: driver(seen)) ?? panic("open")
    let job = spawn work(db, seen)
    job.cancel()
    assert(seen.begun.load() > 0 or seen.closed.load() == 0, "closed though nothing was sent")
    assert(not seen.worked.load() or seen.ended.load() > 0, "neither COMMIT nor ROLLBACK was sent")
}
"#;

/// A cancellation that comes once a connection left the pool, and before the
/// call has it: the connection goes back, or is closed, and is never lost.
const CHECKOUT: &str = r#"
import std.sql
import std.sync

fn driver(opened: sync.Atomic[Int], closed: sync.Atomic[Int]): sql.Driver {
    sql.Driver {
        system: "recording"
        placeholder: _ => "?"
        identifier: name => name
        place: _ => ("recording", none)
        connect: (_: String): sql.Connection ! sql.SqlError {
            _ = opened.add(1)
            sql.Connection {
                run: (_: sql.Statement): sql.Outcome ! sql.SqlError {
                    sql.Outcome { columns: [], rows: [], affected: 0, lastId: none }
                }
                close: () {
                    _ = closed.add(1)
                }
            }
        }
    }
}

fn work(db: sql.Database, inside: Bool) {
    if inside {
        _ = db.transaction((_tx): !sql.SqlError {})
    } else {
        _ = db.execute("x")
    }
}

fn cancelled(inside: Bool) {
    let opened = sync.Atomic(0)
    let closed = sync.Atomic(0)
    let db = sql.open("recording:", connections: 1, driver: driver(opened, closed)) ?? panic("open")
    let job = spawn work(db, inside)
    job.cancel()
    assert(db.execute("after").isOk())
    db.close()
    assert(opened.load() == closed.load(), "opened {opened.load()}, closed {closed.load()}")
}

fn closedMeanwhile(inside: Bool) {
    let opened = sync.Atomic(0)
    let closed = sync.Atomic(0)
    let db = sql.open("recording:", connections: 1, driver: driver(opened, closed)) ?? panic("open")
    let job = spawn work(db, inside)
    db.close()
    job.wait()
    assert(opened.load() == closed.load(), "opened {opened.load()}, closed {closed.load()}")
}

test closedDuringAQuery {
    closedMeanwhile(false)
}

test closedDuringATransaction {
    closedMeanwhile(true)
}

test cancelledQuery {
    cancelled(false)
}

test cancelledTransaction {
    cancelled(true)
}
"#;

/// The owner of a transaction waits for a child's call that is still
/// running, or finds that it left: the commit goes after it, and no order
/// of the two loses the wake.
const DEPARTURE: &str = r#"
import std.sql
import std.sync

fn driver(reading: sync.Atomic[Bool], early: sync.Atomic[Bool]): sql.Driver {
    sql.Driver {
        system: "recording"
        placeholder: _ => "?"
        identifier: name => name
        place: _ => ("recording", none)
        connect: (_: String): sql.Connection ! sql.SqlError {
            sql.Connection {
                run: (statement): sql.Outcome ! sql.SqlError {
                    if statement.operation == sql.Operation.Commit and reading.load() {
                        early.store(true)
                    }
                    sql.Outcome { columns: [], rows: [], affected: 0, lastId: none }
                }
                close: () {}
            }
        }
    }
}

test theLastCallLetsTheOwnerCommit {
    let reading = sync.Atomic(false)
    let early = sync.Atomic(false)
    var db = sql.open("recording:", connections: 1, driver: driver(reading, early)) ?? panic("open")
    db.use(
        (statement, next) {
            if statement.operation != sql.Operation.Execute {
                return next(statement)?
            }
            reading.store(true)
            defer {
                reading.store(false)
            }
            next(statement)?
        },
    )
    let child =
        db.transaction(
            (tx): Join[sql.Done ! sql.SqlError] ! sql.SqlError {
                let job = spawn tx.execute("read")
                job
            },
        ) ??
            panic("the transaction did not commit")
    match child.wait() {
        ok(_) => {}
        err(error) => assert(error.message == "transaction expired")
    }
    assert(not early.load(), "the commit went before the call left")
}
"#;

/// An owner cancelled while it waits for a call drains again in the
/// cleanup, and the rollback goes only after the call. Nothing else keeps
/// the call out of the next transaction of the same connection.
const DRAIN: &str = r#"
import std.sql
import std.sync
import std.testing

type Server = {
    ran: sync.Mutex[Array[String]]
    closed: sync.Atomic[Int]
}

fn driver(server: Server): sql.Driver {
    sql.Driver {
        system: "recording"
        placeholder: _ => "?"
        identifier: name => name
        place: _ => ("recording", none)
        connect: (_: String): sql.Connection ! sql.SqlError {
            sql.Connection {
                run: (statement): sql.Outcome ! sql.SqlError {
                    server.ran.update(ran => ran.push(statement.text))
                    sql.Outcome { columns: [], rows: [], affected: 0, lastId: none }
                }
                close: () {
                    _ = server.closed.add(1)
                }
            }
        }
    }
}

// The call is not the owner's child, so that no cancellation reaches it.
fn call(given: Receiver[sql.Database]) {
    let tx = given.receive() ?? panic("no transaction")
    _ = tx.execute("late")
}

fn work(db: sql.Database, give: Sender[sql.Database], entered: Receiver[Unit]) {
    _ = db.transaction(
        (tx): !sql.SqlError {
            give.send(tx)
            _ = entered.receive()
        },
    )
}

fn stop(job: Join[Unit]) {
    job.cancel()
}

test cancelledWhileItDrains {
    let result = testing.withVirtualTime(
        (clock): !sql.SqlError {
            let server = Server { ran: sync.Mutex([]), closed: sync.Atomic(0) }
            let gate = sync.Semaphore(1)
            let held = gate.acquire()
            let (inside, entered) = channel[Unit](1)
            var db = sql.open("recording:", connections: 1, driver: driver(server))?
            db.use(
                (statement, next) {
                    if statement.text == "late" {
                        inside.send(())
                        gate.acquire().release()
                    }
                    next(statement)?
                },
            )
            let (give, given) = channel[sql.Database](1)
            let late = spawn call(given)
            let job = spawn work(db, give, entered)
            clock.settle()
            let stopping = spawn stop(job)
            clock.settle()
            assert(server.ran.get() == ["BEGIN"], "the rollback did not wait for the call")
            assert(server.closed.load() == 0)
            held.release()
            stopping.wait()
            late.wait()
            assert(server.ran.get() == ["BEGIN", "late", "ROLLBACK"])
            db.transaction(
                (tx): !sql.SqlError {
                    _ = tx.execute("after")?
                },
            )?
            assert(server.ran.get() == ["BEGIN", "late", "ROLLBACK", "BEGIN", "after", "COMMIT"])
            assert(server.closed.load() == 0, "the connection was not kept")
        },
    )
    assert(result.isOk())
}
"#;

/// Runs the tests of a package, each of which has to pass.
fn passes(name: &str, program: &str, options: &[&str], tests: &[&str]) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("src/main_test.to"), program).unwrap();
    let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
    let output = command.arg("test").args(options).current_dir(&dir).output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "{stdout}{stderr}");
    for test in tests {
        assert!(stdout.contains(&format!("{test} ... ok")), "{stdout}");
    }
}

#[test]
fn a_rollback_waits_for_its_answer() {
    passes("sql-rollback", ROLLBACK, &[], &["cancelledWhileItWaits", "deadlineInCallback", "fiveSecondsAfterAnError"]);
}

/// In every order of the tasks, as the gap is a few instructions wide.
#[test]
fn a_boundary_never_sent_leaves_the_connection() {
    passes("sql-boundary", BOUNDARY, &["--schedules", "all"], &["cancelledBeforeTheDriver"]);
}

#[test]
fn a_cancelled_checkout_loses_no_connection() {
    passes(
        "sql-checkout",
        CHECKOUT,
        &["--schedules", "all"],
        &["cancelledQuery", "cancelledTransaction", "closedDuringAQuery", "closedDuringATransaction"],
    );
}

/// In the first of the orders, which are thousands: a wait that is told
/// without looking again fails within them.
#[test]
fn the_last_call_wakes_the_owner() {
    passes("sql-departure", DEPARTURE, &["--schedules", "all:200"], &["theLastCallLetsTheOwnerCommit"]);
}

#[test]
fn a_cancelled_drain_waits_again() {
    passes("sql-drain", DRAIN, &[], &["cancelledWhileItDrains"]);
}

/// Servers that take a connection and do not finish opening it, all at once,
/// as their ten seconds are real.
const OPENING: &str = r#"
import std.net
import std.sql
import std.sync
import std.testing
import std.time

fn message(kind: Char, body: Array[Byte]): Array[Byte] {
    let length = body.length() + 4
    [
        Byte(UInt8.wrapping(kind.code())),
        Byte(0u8),
        Byte(0u8),
        Byte(UInt8.wrapping(length / 256)),
        Byte(UInt8.wrapping(length)),
    ].concat(body)
}

/// Waits for the client's next message, and answers.
fn answers(stream: net.Stream, bytes: Array[Byte]): !net.NetError {
    _ = stream.read()?
    stream.writeBytes(bytes)?
}

fn accepts(listener: net.Listener, serve: fn(net.Stream): !net.NetError): !net.NetError {
    let stream = listener.accept()?
    listener.close()
    serve(stream)?
}

/// The URL of a server that gives its only connection to `serve`.
fn served(
    scheme: String,
    options: String,
    serve: fn(net.Stream): !net.NetError,
): String ! net.NetError {
    let listener = net.listen("127.0.0.1", 0)?
    let port = listener.address().port
    _ = spawn detached accepts(listener, serve)
    "{scheme}://ada:word@127.0.0.1:{port}/app?{options}"
}

/// Until the client goes.
fn silence(stream: net.Stream): !net.NetError {
    _ = stream.readAll()?
}

const Ready: Array[Byte] = [Byte(73u8)]

/// Each of its messages comes soon after the one before, for longer than the
/// ten seconds, and then it is open.
fn drips(stream: net.Stream): !net.NetError {
    answers(stream, accepted())?
    for _ in 0..40 {
        // Time is what is under test.
        time.sleep(time.milliseconds(500))
        stream.writeBytes(message('N', [Byte(0u8)]))?
    }
    stream.writeBytes(message('Z', Ready))?
    silence(stream)?
}

/// The ten seconds are the network's, and go by where the program's clock
/// stands still.
fn refusedOnAStillClock(url: String) {
    testing.withVirtualTime((_) { refused(url) })
}

fn accepted(): Array[Byte] {
    message('R', [Byte(0u8)].repeat(4))
}

fn refused(url: String) {
    let place = url.split("@")[1].split("/")[0]
    match sql.open(url) {
        ok(_) => panic("{url} opened")
        err(error) => {
            assert(error.kind == sql.ErrorKind.Connection, "{url}: {error}")
            assert(error.message == "{place}: the operation timed out", "{url}: {error}")
        }
    }
}

fn allRefused(urls: Array[String], ended: sync.Atomic[Bool]) {
    let started = time.now()
    let jobs = urls.map(url => spawn refused(url))
    for job in jobs {
        job.wait()
    }
    ended.store(true)
    assert(started.elapsed() > time.seconds(9))
}

fn opensInItsDefer(url: String, inside: Sender[Unit]) {
    defer {
        _ = sql.open(url)
    }
    _ = inside.send(())
    time.sleep(time.hours(1))
}

test tenSecondsToOpen {
    // A connection that opened has no limit: its statement is answered once
    // the ten seconds of those below, which began later, are over.
    let (over, told) = channel[Unit](1)
    let opens =
        served(
            "postgres",
            "",
            (stream): !net.NetError {
                answers(stream, accepted().concat(message('Z', Ready)))?
                _ = stream.read()?
                _ = told.receive()
                stream.writeBytes(message('C', "DONE 1\0".bytes()).concat(message('Z', Ready)))?
                silence(stream)?
            },
        )?
    let db = sql.open(opens)?
    let slow = spawn db.execute("SLOW")

    let silent = served("postgres", "", silence)?
    let urls = [
        silent,
        served("mysql", "", silence)?,
        served(
            "postgres",
            "sslmode=require",
            (stream): !net.NetError {
                // It agrees to TLS and does not begin it.
                answers(stream, [Byte(83u8)])?
                silence(stream)?
            },
        )?,
        served("postgres", "", drips)?,
    ]
    let ended = sync.Atomic(false)
    let opening = spawn allRefused(urls, ended)
    let still = spawn refusedOnAStillClock(served("postgres", "", drips)?)

    // In a cleanup of a task that was cancelled the network does not wait.
    let (inside, entered) = channel[Unit](1)
    let another = net.listen("127.0.0.1", 0)?
    let stopped =
        spawn opensInItsDefer("postgres://ada@127.0.0.1:{another.address().port}/app", inside)
    _ = entered.receive()
    stopped.cancel()
    assert(not ended.load(), "a cancelled task waited for the opening of its defer")

    opening.wait()
    still.wait()
    _ = over.send(())
    let done = slow.wait()?
    assert(done.affected == 1, "{done.affected}")
    db.close()
    another.close()
}
"#;

#[test]
fn a_connection_opens_in_ten_seconds() {
    passes("sql-opening", OPENING, &[], &["tenSecondsToOpen"]);
}

/// A server that answers at once, beside a task that sleeps: in an order given
/// to the tasks the program's clock goes ahead to the end of that sleep, and
/// the ten seconds of the opening do not.
const OPENS: &str = r#"
import std.net
import std.sql
import std.time

fn message(kind: Char, body: Array[Byte]): Array[Byte] {
    let zero = Byte(0u8)
    [Byte(UInt8.wrapping(kind.code())), zero, zero, zero, Byte(UInt8.wrapping(body.length() + 4))]
        .concat(body)
}

fn serves(listener: net.Listener): !net.NetError {
    let stream = listener.accept()?
    _ = stream.read()?
    stream.writeBytes(message('R', [Byte(0u8)].repeat(4)))?
    stream.writeBytes(message('Z', "I".bytes()))?
    _ = stream.readAll()?
}

fn sleeps() {
    for {
        time.sleep(time.seconds(30))
    }
}

test itOpensBesideATaskThatSleeps {
    let listener = net.listen("127.0.0.1", 0)?
    let server = spawn serves(listener)
    let beside = spawn sleeps()
    let opened = sql.open("postgres://ada@127.0.0.1:{listener.address().port}/app")
    beside.cancel()
    match opened {
        ok(db) => db.close()
        err(error) => panic("{error}")
    }
    _ = server.wait()
}
"#;

#[test]
fn a_connection_opens_in_any_order_of_the_tasks() {
    passes("sql-opens", OPENS, &["--schedules", "all:100"], &["itOpensBesideATaskThatSleeps"]);
}

/// A server that sends one array, of six dimensions of which the last has size
/// 0: 220 bytes that say 40 to the fifth lists.
const HOLLOW: &str = r#"
import std.console
import std.net
import std.sql

fn bytes(values: Array[Int]): Array[Byte] {
    values.map(value => Byte(UInt8.wrapping(value)))
}

fn message(kind: Char, body: Array[Byte]): Array[Byte] {
    bytes([kind.code(), 0, 0, 0, body.length() + 4]).concat(body)
}

fn serves(listener: net.Listener): !net.NetError {
    let stream = listener.accept()?
    var array = bytes([0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0, 23])
    for size in [40, 40, 40, 40, 40, 0] {
        array.extend(bytes([0, 0, 0, size, 0, 0, 0, 1]))
    }
    array.extend(bytes([0]).repeat(160))
    let column = bytes([0, 1]).concat("n\0".bytes()).concat(bytes([0, 0, 0, 0, 0, 0, 0, 0, 3, 239]))
    let ready = message('Z', "I".bytes())
    let answers = [
        message('R', bytes([0, 0, 0, 0])),
        ready,
        message('1', []),
        message('t', bytes([0, 0])),
        message('T', column.concat(bytes([0, 0, 0, 0, 0, 0, 0, 0]))),
        ready,
        message('2', []),
        message('D', bytes([0, 1, 0, 0, 0, array.length()]).concat(array)),
        message('C', "SELECT 1\0".bytes()),
        ready,
    ]
    for answer in answers {
        stream.writeBytes(answer)?
    }
    _ = stream.readAll()?
}

fn main(): !(net.NetError | sql.SqlError) {
    let listener = net.listen("127.0.0.1", 0)?
    let server = spawn serves(listener)
    let db = sql.open("postgres://ada@127.0.0.1:{listener.address().port}/app", connections: 1)?
    for row in db.rows[Array[Int]]("SELECT 1")? {
        console.println("{row?}")
    }
    db.close()
    _ = server.wait()
}
"#;

/// Under a limit of memory, which a system without one for data leaves out: to
/// go through those lists takes gigabytes.
#[test]
fn an_array_without_values_takes_no_memory() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sql-hollow");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("hollow.to"), HOLLOW).unwrap();
    let mut build = common::command(env!("CARGO_BIN_EXE_tondo"));
    let built = build.args(["build", "hollow.to", "-o", "hollow"]).current_dir(&dir).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let mut limited = common::command("sh");
    limited.args(["-c", "ulimit -d 2097152 2>/dev/null; exec ./hollow"]).current_dir(&dir);
    let output = limited.output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success() && stdout == "[]\n", "{}: {stdout}{stderr}", output.status);
}

/// What a server or a driver does after the program wants no more of it.
const LEAVING: &str = r#"
import std.net
import std.sql
import std.sync
import std.testing
import std.time

/// A driver whose cursor gives a row and then hangs, also as it closes.
fn hanging(closed: sync.Atomic[Int]): sql.Driver {
    sql.Driver {
        system: "hanging"
        placeholder: _ => "?"
        identifier: name => name
        place: _ => ("", none)
        connect: _ => sql.Connection {
            run: _ => sql.Outcome { columns: [], rows: [], affected: 0, lastId: none }
            close: () {
                _ = closed.add(1)
            }
            rows: (_): sql.Cursor ! sql.SqlError {
                let given = sync.Atomic(false)
                sql.Cursor {
                    columns: ["n"]
                    next: () {
                        if given.swap(true) {
                            time.sleep(time.hours(1))
                        }
                        [[sql.Value.Int(1)]]
                    }
                    close: () => time.sleep(time.hours(1))
                }
            }
        }
    }
}

fn leaves(db: sql.Database): !sql.SqlError {
    for row in db.rows[Int]("SELECT n")? {
        assert(row? == 1)
        break
    }
}

test fiveSecondsForNextAndClose {
    let result = testing.withVirtualTime(
        (clock): !sql.SqlError {
            let closed = sync.Atomic(0)
            let db = sql.open("hanging:", driver: hanging(closed))?
            let job = spawn leaves(db)
            clock.settle()
            clock.advance(time.milliseconds(4999))
            assert(closed.load() == 0)
            clock.advance(time.milliseconds(1))
            assert(closed.load() == 1)
            job.wait()?
        },
    )
    assert(result.isOk())
}

fn accepts(listener: net.Listener, serve: fn(net.Stream): !net.NetError): !net.NetError {
    let stream = listener.accept()?
    listener.close()
    serve(stream)?
}

/// A database whose server gives its only connection to `serve`.
fn served(
    scheme: String,
    serve: fn(net.Stream): !net.NetError,
): sql.Database ! (net.NetError | sql.SqlError) {
    let listener = net.listen("127.0.0.1", 0)?
    let port = listener.address().port
    _ = spawn detached accepts(listener, serve)
    sql.open("{scheme}://ada@127.0.0.1:{port}/app", connections: 1)?
}

/// Rows with no end, faster than anyone reads them, until the client goes.
fn floods(stream: net.Stream, row: Array[Byte]): !net.NetError {
    let many = row.repeat(20_000)
    for {
        stream.writeBytes(many)?
    }
}

fn bytes(values: Array[Int]): Array[Byte] {
    values.map(value => Byte(UInt8.wrapping(value)))
}

fn message(kind: Char, body: Array[Byte]): Array[Byte] {
    let length = body.length() + 4
    bytes([kind.code(), 0, 0, length / 256, length]).concat(body)
}

fn postgres(stream: net.Stream): !net.NetError {
    let ready = message('Z', bytes([73]))
    _ = stream.read()?
    stream.writeBytes(message('R', bytes([0, 0, 0, 0])).concat(ready))?
    let asked = stream.read()? ?? []
    if asked.get(0) == Byte(80u8) {
        // Parse and Describe: no parameters, and a column `n` of text.
        let column = bytes([0, 1])
            .concat("n\0".bytes())
            .concat(bytes([0, 0, 0, 0, 0, 0, 0, 0, 0, 25, 255, 255, 255, 255, 255, 255, 0, 0]))
        stream.writeBytes(
            message('1', [])
                .concat(message('t', bytes([0, 0])))
                .concat(message('T', column))
                .concat(ready),
        )?
        _ = stream.read()?
        stream.writeBytes(message('2', []))?
    }
    floods(stream, message('D', bytes([0, 1, 0, 0, 0, 1, 55])))?
}

fn packet(sequence: Int, body: Array[Byte]): Array[Byte] {
    bytes([body.length(), 0, 0, sequence]).concat(body)
}

/// Greets a connection, and takes whoever it is.
fn greets(stream: net.Stream): !net.NetError {
    let capabilities = 0x200 | 0x2000 | 0x8000 | 0x10000 | 0x80000 | 0x100000
    let greeting = bytes([10])
        .concat("8.4.0\0".bytes())
        .concat(bytes([1, 0, 0, 0]))
        .concat("abcdefgh\0".bytes())
        .concat(bytes([capabilities, capabilities >> 8, 45, 2, 0]))
        .concat(bytes([capabilities >> 16, capabilities >> 24, 21]))
        .concat(bytes([0]).repeat(10))
        .concat("ijklmnopqrst\0mysql_native_password\0".bytes())
    stream.writeBytes(packet(0, greeting))?
    _ = stream.read()?
    stream.writeBytes(packet(2, bytes([0, 0, 0, 2, 0, 0, 0])))?
}

fn mysql(stream: net.Stream): !net.NetError {
    greets(stream)?
    // The statement: its id, and no columns nor parameters told yet.
    _ = stream.read()?
    stream.writeBytes(packet(1, bytes([0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])))?
    // A column `n` of one byte and, with no cursor, its rows.
    _ = stream.read()?
    let column = bytes([0, 0, 0, 0, 1])
        .concat("n".bytes())
        .concat(bytes([0, 12, 63, 0, 4, 0, 0, 0, 1, 0, 0, 0, 0, 0]))
    stream.writeBytes(
        packet(1, bytes([1])).concat(packet(2, column)).concat(packet(3, bytes([254, 0, 0, 2, 0]))),
    )?
    floods(stream, packet(4, bytes([0, 0, 1])))?
}

fn stopped[T](result: T ! time.TimedOut) {
    assert(result.isErr(), "the statement ended before its deadline")
}

test aDeadlineEndsRowsThatNeverPause {
    let limit = time.milliseconds(100)
    let first = served("postgres", postgres)?
    stopped(within limit { first.query[String]("SELECT n").isOk() })
    let text = served("postgres", postgres)?
    stopped(within limit { text.execute(sql.raw("SELECT n")).isOk() })
    let second = served("mysql", mysql)?
    stopped(within limit { second.query[Int]("CALL n").isOk() })
}

/// Answers one statement, and then nothing more, to any connection.
fn silent(listener: net.Listener, asked: sync.Atomic[Bool]): !net.NetError {
    let ready = message('Z', bytes([73]))
    let stream = listener.accept()?
    _ = stream.read()?
    let key = message('K', bytes([0, 0, 0, 1, 0, 0, 0, 2]))
    stream.writeBytes(message('R', bytes([0, 0, 0, 0])).concat(key).concat(ready))?
    _ = stream.read()?
    stream.writeBytes(message('C', "DO\0".bytes()).concat(ready))?
    let other = listener.accept()?
    asked.store(true)
    _ = other.readAll()?
    _ = stream.readAll()?
    listener.close()
}

test aSilentServerIsAskedToStopForASecond {
    let listener = net.listen("127.0.0.1", 0)?
    let port = listener.address().port
    let asked = sync.Atomic(false)
    _ = spawn detached silent(listener, asked)
    let db = sql.open("postgres://ada@127.0.0.1:{port}/app?sslmode=disable", connections: 1)?
    _ = db.execute("FIRST")?
    let began = time.now()
    stopped(within time.milliseconds(300) { db.execute("SECOND").isOk() })
    // Time is what is under test: a second more, and not the five of a cleanup.
    let spent = began.elapsed()
    assert(spent < time.seconds(4), "{spent}")
    assert(asked.load(), "the server was not asked to stop it")
}

/// As `silent`, for MySQL, and ends once both connections were closed.
fn silentMysql(listener: net.Listener): !net.NetError {
    let stream = listener.accept()?
    greets(stream)?
    _ = stream.read()?
    stream.writeBytes(packet(1, bytes([0, 0, 0, 2, 0, 0, 0])))?
    let other = listener.accept()?
    _ = other.readAll()?
    _ = stream.readAll()?
    listener.close()
}

test aSilentMysqlIsAskedToStopForASecond {
    let listener = net.listen("127.0.0.1", 0)?
    let port = listener.address().port
    let server = spawn silentMysql(listener)
    let db = sql.open("mysql://ada@127.0.0.1:{port}/app", connections: 1)?
    _ = db.execute("FIRST")?
    let began = time.now()
    stopped(within time.milliseconds(300) { db.execute("SECOND").isOk() })
    // Time is what is under test: a second more, and not the five of a cleanup.
    let spent = began.elapsed()
    assert(spent >= time.seconds(1) and spent < time.seconds(4), "{spent}")
    server.wait()?
}

/// Its five seconds are real, as the rows leave the clock no pause.
test rowsThatNeverPauseAreLeft {
    leaves(served("mysql", mysql)?)?
}
"#;

#[test]
fn a_read_is_left_in_five_seconds() {
    passes(
        "sql-leaving",
        LEAVING,
        &[],
        &[
            "fiveSecondsForNextAndClose",
            "aDeadlineEndsRowsThatNeverPause",
            "aSilentServerIsAskedToStopForASecond",
            "aSilentMysqlIsAskedToStopForASecond",
            "rowsThatNeverPauseAreLeft",
        ],
    );
}

/// A file that ends the process between a migration and its row.
const CUT: &str = r#"
import std.env
import std.fs
import std.process
import std.sql

fn main(): !sql.SqlError {
    let db = sql.open("sqlite:app.db")?
    let files = fs.memory()
    _ = files.writeText("1.sql", "CREATE TABLE plain (v INTEGER);")
    // What it does after its BEGIN is one with its row.
    _ = files.writeText("2.sql", "COMMIT; PRAGMA foreign_keys = OFF; BEGIN; CREATE TABLE own (v INTEGER);")
    let cut = env.get("CUT") ?? ""
    var watched = db
    watched.use((statement, next) {
        if statement.parameters.contains(sql.Value.Text(cut)) and statement.operation == sql.Operation.Execute {
            process.exit(7)
        }
        next(statement)?
    })
    let done = db.queryOne[Int]("SELECT count(*) FROM sqlite_master WHERE name IN ('plain', 'own')")?
    let rows = if db.queryOne[Int]("SELECT count(*) FROM sqlite_master WHERE name = 'tondo_migrations'")? == 1 {
        db.queryOne[Int]("SELECT count(*) FROM tondo_migrations")?
    } else {
        0
    }
    assert(done == rows, "{done} done, {rows} recorded")
    watched.migrate(files)?
    assert(db.queryOne[Int]("SELECT count(*) FROM tondo_migrations")? == 2)
    db.close()
}
"#;

/// Rows read while the server still has more: the queries that never end give
/// their first rows, and a connection goes on after an early end.
const ROWS: &str = r#"
import std.console
import std.diagnostics
import std.env
import std.sql
import std.time

type Word = {
    id: Int
    word: String
}

// In the list, as in FROM the server would make every row first.
const Endless: String = "SELECT generate_series(1, 9000000000000000)"

fn first(db: sql.Database, count: Int): Array[Int] ! sql.SqlError {
    var found: Array[Int] = []
    for row in db.rows[Int](sql.raw(Endless))? {
        found.push(row?)
        if found.length() == count {
            break
        }
    }
    found
}

// The bytes of the heap in use, those of the driver's blocks too.
fn held(): Int {
    var bytes = 0
    for metric in diagnostics.metrics() {
        if metric.name == "memory.held" {
            bytes = metric.value
        }
    }
    bytes
}

// The most a read of 20 MB holds, of rows that never end.
fn heldAtMost(db: sql.Database): Int ! sql.SqlError {
    let before = held()
    var most = 0
    var passed = 0
    for text in db.rows[String](
        "SELECT lpad(generate_series(1, 9000000000000000)::text, 1000, '0')",
    )? {
        passed += text?.byteLength()
        if passed % 100_000 == 0 {
            most = most.max(held() - before)
        }
        if passed == 20_000_000 {
            break
        }
    }
    most
}

fn said(opened: sql.Rows[Int] ! sql.SqlError) {
    match opened {
        ok(rows) => {
            for row in rows {
                match row {
                    ok(value) => console.println("row {value}")
                    err(error) => console.println("then {error.kind} {error.code ?? ""}")
                }
            }
        }
        err(error) => console.println("not opened: {error.kind} {error.code ?? ""}")
    }
}

fn closed(rows: sql.Rows[Int]) {
    match rows.close() {
        ok(_) => console.println("closed")
        err(error) => console.println("closed with {error.kind} {error.code ?? ""}")
    }
}

fn slow(db: sql.Database, reading: Sender[Int]): !sql.SqlError {
    // The second row comes after an hour.
    for row in db.rows[Int](
        "SELECT n::bigint FROM generate_series(1, 2) n WHERE n = 1 OR pg_sleep(3600) IS NOT NULL",
    )? {
        reading.send(row?)
    }
}

fn main(): !sql.SqlError {
    // One connection, which every part has to leave ready.
    let db = sql.open(env.get("DATABASE_URL") ?? "", connections: 1)?
    // An array of size 0, which one without values has nowhere else.
    for row in db.rows[Array[Int]]("SELECT ''::int2vector::int2[]")? {
        assert(row? == [])
    }
    let types = "SELECT proargtypes::oid[] FROM pg_proc WHERE proname IN ('now', 'pg_sleep') ORDER BY proname"
    assert(db.query[Array[Int]](sql.raw(types))? == [[], [701]])
    let nested = db.query[Array[Array[Int?]]]("SELECT ARRAY[[1, NULL, 3], [4, 5, 6]]")?
    assert(nested == [[[some(1), none, some(3)], [some(4), some(5), some(6)]]], "{nested}")
    defer db.close()
    let backend = db.queryOne[Int]("SELECT pg_backend_pid()")?
    _ = db.execute("DROP TABLE IF EXISTS words")?
    _ = db.execute("CREATE TABLE words (id INT PRIMARY KEY, word TEXT)")?
    _ = db.execute("INSERT INTO words VALUES (1, 'one'), (2, 'two'), (3, NULL)")?
    for row in db.rows[Word]("SELECT id, word FROM words WHERE id < {3} ORDER BY id")? {
        console.println("{row?.word}")
    }
    console.println("{first(db, 5)?}")
    console.println("{first(db, 3000)?.last()}")
    var total = 0
    for row in db.rows[Int]("SELECT generate_series(1, 200000)")? {
        total += row?
    }
    console.println("total {total}")
    let most = heldAtMost(db)?
    console.println(
        "20 MB passed, {if most < 2_000_000 { "under a tenth" } else { "{most}" }} held",
    )
    // Refused before a row, and in the middle.
    said(db.rows[Int]("SELECT nothing FROM words"))
    said(db.rows[Int]("SELECT id / (id - 1) FROM words ORDER BY id"))
    said(db.rows[Int]("SELECT 6 / (3 - n) FROM generate_series(1, 3) n"))
    said(db.rows[Int]("SELECT id FROM words WHERE id > 100"))
    // A kept statement whose table changed.
    for _ in db.rows[Int]("SELECT * FROM words WHERE id > {100}")? {}
    _ = db.execute("ALTER TABLE words ADD COLUMN more INT")?
    for _ in db.rows[Int]("SELECT * FROM words WHERE id > {100}")? {}
    // A write gives its rows too, all of them made.
    for row in db.rows[Int]("INSERT INTO words VALUES (4, 'four', 4), (5, 'five', 5) RETURNING id")? {
        console.println("wrote {row?}")
        break
    }
    console.println("{db.queryOne[Int]("SELECT count(*) FROM words")?} words")
    // One that the server refuses only as it commits, once it gave the rows.
    _ = db.execute("DROP TABLE IF EXISTS later")?
    _ = db.execute("CREATE TABLE later (v INT UNIQUE DEFERRABLE INITIALLY DEFERRED)")?
    _ = db.execute("INSERT INTO later VALUES (1)")?
    let twice: sql.Query = "INSERT INTO later VALUES (1), (2), (3) RETURNING v"
    said(db.rows[Int](twice))
    closed(db.rows[Int](twice)?)
    console.println("stored {db.query[Int]("SELECT v FROM later")?}")
    _ = db.execute("DROP TABLE later")?
    db.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("DELETE FROM words WHERE id = 1")?
            console.println("{first(tx, 2)?} in a transaction")
            for _ in tx.rows[Int](sql.raw(Endless))? {
                match tx.execute("DELETE FROM words") {
                    ok(_) => console.println("deleted")
                    err(error) => console.println(error.message)
                }
                break
            }
            _ = tx.execute("DELETE FROM words WHERE id = 2")?
        },
    )?
    let kept = db.transaction(tx => tx.rows[Int](sql.raw(Endless)))?
    var last = ""
    for row in kept {
        last = match row {
            ok(_) => "a row"
            err(error) => error.message
        }
    }
    console.println("after it: {last}")
    console.println("{db.query[Int]("SELECT id FROM words ORDER BY id")?}")
    console.println(
        "the same connection: {db.queryOne[Int]("SELECT pg_backend_pid()")? == backend}",
    )
    // Stopped as it waits for the server, which may cost the connection.
    let (reading, read) = channel[Int](1)
    let job = spawn slow(db, reading)
    console.println("slow {read.receive() ?? 0}")
    job.cancel()
    console.println("{db.queryOne[Int]("SELECT count(*) FROM words")?} words")
    // A write whose commit waits: its last row comes before that, and leaving
    // the loop gives the commit five seconds.
    _ = db.execute("DROP TABLE IF EXISTS slowly")?
    _ = db.execute("CREATE TABLE slowly (v INT)")?
    _ =
        db.execute(
            "CREATE OR REPLACE FUNCTION dawdle() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(600); RETURN NULL; END $$",
        )?
    _ =
        db.execute(
            "CREATE CONSTRAINT TRIGGER dawdles AFTER INSERT ON slowly DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION dawdle()",
        )?
    let started = time.now()
    for row in db.rows[Int]("INSERT INTO slowly VALUES (1), (2) RETURNING v")? {
        let v = row?
        console.println("before the commit {v}")
        if v == 2 {
            break
        }
    }
    // Time is what is under test: the commit takes ten minutes.
    console.println("left in time: {started.elapsed() < time.minutes(5)}")
    // The server goes on with it, and keeps the table.
    _ =
        db.query[Bool](
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE query LIKE 'INSERT INTO slowly%'",
        )?
    _ = db.execute("DROP TABLE slowly")?
    // Left as the server makes a row that takes an hour, asked for with those
    // before it: it has five seconds.
    for text in db.rows[String](
        "SELECT repeat('x', 40000) || n FROM generate_series(1, 5) n WHERE n < 5 OR pg_sleep(3600) IS NOT NULL",
    )? {
        // Time is what is under test: the reader gets as far as the rows it
        // may keep, and then does not wait for the server.
        time.sleep(time.milliseconds(500))
        console.println("left at {text?.byteLength()}")
        break
    }
    console.println("{db.queryOne[Int]("SELECT count(*) FROM words")?} words")
    _ = db.execute("DROP TABLE words")?
}
"#;

const ROWS_GIVEN: &str = "one
two
[1, 2, 3, 4, 5]
some(3000)
total 20000100000
20 MB passed, under a tenth held
not opened: Syntax 42703
not opened: Other 22012
row 3
row 6
then Other 22012
wrote 4
5 words
row 1
row 2
row 3
then Unique 23505
closed with Unique 23505
stored [1]
[1, 2] in a transaction
the transaction still reads the rows of a query: read them to the end, or close them, before its next statement
after it: transaction expired
[3, 4, 5]
the same connection: true
slow 1
3 words
before the commit 1
before the commit 2
left in time: true
left at 40001
3 words
";

/// The same against MySQL, whose cursor the server fills before it gives the
/// first row, and which opens none for some statements.
const ROWS_MYSQL: &str = r#"import std.console
import std.diagnostics
import std.env
import std.sql
import std.time

type Word = {
    id: Int
    word: String?
}

type Plan = {
    extra: String
}

type Variable = {
    variableName: String
}

type Day = {
    day: String
    beside: Int
}

// More than the server sends or the program holds at once.
const Many: String = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 200000) SELECT x FROM n"

fn first(db: sql.Database, count: Int): Array[Int] ! sql.SqlError {
    var found: Array[Int] = []
    for row in db.rows[Int](sql.raw(Many))? {
        found.push(row?)
        if found.length() == count {
            break
        }
    }
    found
}

// The bytes of the heap in use, those of the driver's blocks too.
fn held(): Int {
    var bytes = 0
    for metric in diagnostics.metrics() {
        if metric.name == "memory.held" {
            bytes = metric.value
        }
    }
    bytes
}

// The most a read of 20 MB holds.
fn heldAtMost(db: sql.Database): Int ! sql.SqlError {
    let before = held()
    var most = 0
    var passed = 0
    for text in db.rows[String](
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 20000) SELECT LPAD(x, 1000, '0') FROM n",
    )? {
        passed += text?.byteLength()
        if passed % 100_000 == 0 {
            most = most.max(held() - before)
        }
    }
    console.println("passed {passed}")
    most
}

fn said(opened: sql.Rows[Int] ! sql.SqlError) {
    match opened {
        ok(rows) => {
            for row in rows {
                match row {
                    ok(value) => console.println("row {value}")
                    err(error) => console.println("then {error.kind} {error.code ?? "-"}")
                }
            }
            console.println("read")
        }
        err(error) => console.println("not opened: {error.kind} {error.code ?? ""}")
    }
}

fn main(): !sql.SqlError {
    // One connection, which every part has to leave ready.
    let db = sql.open(env.get("DATABASE_URL") ?? "", connections: 1)?
    defer db.close()
    let connection = db.queryOne[Int]("SELECT CONNECTION_ID()")?
    _ = db.execute("SET SESSION cte_max_recursion_depth = 1000000")?
    _ = db.execute("DROP TABLE IF EXISTS words")?
    _ = db.execute("DROP PROCEDURE IF EXISTS halves")?
    _ = db.execute("DROP PROCEDURE IF EXISTS opens")?
    _ = db.execute("DROP PROCEDURE IF EXISTS waits")?
    _ = db.execute("CREATE TABLE words (id INT PRIMARY KEY, word TEXT)")?
    _ = db.execute("INSERT INTO words VALUES (1, 'one'), (2, 'two'), (3, NULL)")?
    for row in db.rows[Word]("SELECT id, word FROM words WHERE id > {1} ORDER BY id")? {
        console.println("{row?.word}")
    }
    console.println("{first(db, 5)?}")
    console.println("{first(db, 3000)?.last()}")
    var total = 0
    for row in db.rows[Int](sql.raw(Many))? {
        total += row?
    }
    console.println("total {total}")
    let most = heldAtMost(db)?
    console.println("held {if most < 2_000_000 { "under a tenth" } else { "{most}" }}")
    var wide = 0
    for row in db.rows[String]("SELECT REPEAT('x', 300000) FROM words a, words b, words c")? {
        wide += row?.byteLength()
    }
    console.println("wide {wide}")
    said(db.rows[Int]("SELECT nothing FROM words"))
    said(db.rows[Int]("SELECT id FROM words WHERE id > 100"))
    said(db.rows[Int]("INSERT INTO words VALUES (4, 'four')"))
    // The server opens no cursor for these, and sends their rows by itself.
    _ =
        db.execute(
            "CREATE PROCEDURE halves() BEGIN START TRANSACTION; DELETE FROM words; SELECT id FROM words UNION SELECT 7; SELECT 8; SIGNAL SQLSTATE '45000'; END",
        )?
    said(db.rows[Int]("CALL halves()"))
    for row in db.rows[Int]("CALL halves()")? {
        console.println("first of its rows {row?}")
        break
    }
    match db.rows[Int]("CALL halves()")?.close() {
        ok(_) => console.println("closed")
        err(error) => console.println("closed with {error.kind} {error.code ?? ""}")
    }
    // A procedure that leaves its transaction open, whose rows are not read
    // to the end: it is rolled back, and said to who reads them all.
    _ =
        db.execute(
            "CREATE PROCEDURE opens() BEGIN START TRANSACTION; DELETE FROM words; SELECT 1 UNION ALL SELECT 2; END",
        )?
    for row in db.rows[Int]("CALL opens()")? {
        console.println("opened {row?}")
        break
    }
    console.println("{db.queryOne[Int]("SELECT count(*) FROM words")?} words")
    said(db.rows[Int]("CALL opens()"))
    _ = db.execute("DROP PROCEDURE opens")?
    for _ in db.rows[Word]("SHOW TABLES LIKE 'none'")? {}
    // With a cursor the server ends here, for all its clients.
    for plan in db.rows[Plan]("EXPLAIN SELECT 1")? {
        assert(plan?.extra == "No tables used")
    }
    // Its rows come by themselves, and leaving them leaves none behind.
    for _ in db.rows[Variable]("SHOW VARIABLES")? {
        break
    }
    assert(db.queryOne[Int]("SELECT 41 + 1")? == 42)
    console.println("{db.queryOne[Int]("SELECT count(*) FROM words")?} words")
    // The same text by the other way, whole and left early.
    for _ in 0..2 {
        for row in db.rows[Int](sql.raw(Many))? {
            assert(row? == 1)
            break
        }
        for _ in db.rows[Int]("SELECT 1")? {}
        console.println(
            "both ways {db.query[Int]("SELECT 1")?} {db.query[Int](sql.raw(Many))?.length()}",
        )
    }
    // Past those that a connection keeps prepared.
    for index in 0..520 {
        for row in db.rows[Int](sql.raw("SELECT {index} UNION ALL SELECT 0"))? {
            assert(row? == index)
            break
        }
    }
    db.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("DELETE FROM words WHERE id = 1")?
            console.println("{first(tx, 2)?} in a transaction")
            for _ in tx.rows[Int](sql.raw(Many))? {
                match tx.execute("DELETE FROM words") {
                    ok(_) => console.println("deleted")
                    err(error) => console.println(error.message)
                }
                break
            }
            _ = tx.execute("DELETE FROM words WHERE id = 2")?
        },
    )?
    let kept = db.transaction(tx => tx.rows[Int](sql.raw(Many)))?
    var last = ""
    for row in kept {
        last = match row {
            ok(_) => "a row"
            err(error) => error.message
        }
    }
    console.println("after it: {last}")
    console.println("{db.query[Int]("SELECT id FROM words ORDER BY id")?}")
    console.println(
        "the same connection: {db.queryOne[Int]("SELECT CONNECTION_ID()")? == connection}",
    )
    // A procedure that waits after its rows: they come before that, and
    // leaving the loop gives the rest five seconds.
    _ =
        db.execute(
            "CREATE PROCEDURE waits() BEGIN SELECT 8 AS n UNION ALL SELECT 9; DO SLEEP(600); END",
        )?
    let started = time.now()
    for row in db.rows[Int]("CALL waits()")? {
        console.println("before the wait {row?}")
        break
    }
    // Time is what is under test: the wait takes ten minutes.
    console.println("left in time: {started.elapsed() < time.minutes(5)}")
    // The server goes on with it, and keeps the procedure.
    for id in db.query[Int](
        "SELECT ID FROM information_schema.PROCESSLIST WHERE INFO LIKE 'DO SLEEP%'",
    )? {
        _ = db.execute(sql.raw("KILL {id}"))?
    }
    _ = db.execute("DROP PROCEDURE waits")?
    _ = db.execute("DROP TABLE words")?
    _ = db.execute("DROP PROCEDURE halves")?
    // The server sends a zero date with no bytes, and then what is beside it.
    _ = db.execute("SET SESSION sql_mode = ''")?
    for row in db.rows[Day]("SELECT CAST('0000-00-00' AS DATE) AS day, 7 AS beside")? {
        assert(row? == Day { day: "0000-00-00", beside: 7 })
    }
}
"#;

const ROWS_MYSQL_GIVEN: &str = "some(two)
none
[1, 2, 3, 4, 5]
some(3000)
total 20000100000
passed 20000000
held under a tenth
wide 8100000
not opened: Syntax 1054
read
read
row 7
then Other 1644
read
first of its rows 7
closed with Other 1644
opened 1
4 words
row 1
row 2
then Other -
read
4 words
both ways [1] 200000
both ways [1] 200000
[1, 2] in a transaction
the transaction still reads the rows of a query: read them to the end, or close them, before its next statement
after it: transaction expired
[3, 4]
the same connection: true
before the wait 8
left in time: true
";

/// A process that ends between a migration and its row leaves both or
/// neither: the next one goes on from there.
#[test]
fn a_migration_and_its_row_are_one() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sql-cut");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), CUT).unwrap();
    for (cut, status) in [("1.sql", 7), ("2.sql", 7), ("", 0), ("", 0)] {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        let output = command.args(["run", "main.to"]).current_dir(&dir).env("CUT", cut).output().unwrap();
        assert_eq!(output.status.code(), Some(status), "{cut}: {}", String::from_utf8_lossy(&output.stderr));
    }
}

/// Waits for the server of a URL to take connections, as a container that
/// starts with the tests does.
fn reachable(url: &str) {
    let address = url.split('@').nth(1).and_then(|rest| rest.split('/').next()).unwrap();
    common::until(&format!("a server at {address}"), || std::net::TcpStream::connect(address).ok());
}

fn check(name: &str, variable: &str, program: &str, expected: &str) {
    let Ok(url) = std::env::var(variable) else { return };
    reachable(&url);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("main.to"), program).unwrap();
    // A server that just started may still refuse its first connections.
    let output = common::until("a run the database does not refuse", || {
        let output = common::command(env!("CARGO_BIN_EXE_tondo"))
            .args(["run", "main.to"])
            .current_dir(&dir)
            .env("DATABASE_URL", &url)
            .env("TONDO_RT_CHECK_LEAKS", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let refused = stderr.contains("connection") || stderr.contains("closed");
        (output.status.success() || !refused).then_some(output)
    });
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert_eq!(stdout, expected, "{stderr}");
    assert!(output.status.success(), "{stderr}");
}

/// The times that a `Duration` does not hold, in PostgreSQL: each is read as
/// a text, which it takes back as the same value, and as a parameter it keeps
/// the moment.
const TIMES: &str = r#"
import std.console
import std.env
import std.sql
import std.time

fn main(): !sql.SqlError {
    let db = sql.open(env.get("DATABASE_URL") ?? "")?
    let texts = [
        "4713-01-01 00:00:00+00 BC",
        "0044-03-15 12:00:00.25+00 BC",
        "0001-01-01 00:00:00+00",
        "1000-01-01 00:00:00+00",
        "1969-12-31 23:59:59.999999+00",
        "2025-12-25 10:20:30.5+00",
        "2262-01-01 00:00:00+00",
        "9999-12-31 23:59:59.5+00",
        "10000-01-01 00:00:00.000001+00",
        "294276-12-31 23:59:59.999999+00",
        "infinity",
        "-infinity",
    ]
    for text in texts {
        let zoned = db.queryOne[String]("SELECT {text}::text::timestamptz")?
        let plain = db.queryOne[String]("SELECT ({text}::text::timestamptz AT TIME ZONE 'UTC')")?
        let day =
            db.queryOne[String]("SELECT ({text}::text::timestamptz AT TIME ZONE 'UTC')::date")?
        console.println("{zoned} | {plain} | {day}")
        let same =
            db.queryOne[Bool]("SELECT {zoned}::text::timestamptz = {text}::text::timestamptz")?
        assert(same, "{zoned} is not {text}")
        let without =
            db.queryOne[Bool](
                "SELECT {plain}::text::timestamp = ({text}::text::timestamptz AT TIME ZONE 'UTC')",
            )?
        assert(without, "{plain} is not {text}")
        assert(db.queryOne[String]("SELECT {day}::text::date")? == day)
        match db.queryOne[time.DateTime]("SELECT {text}::text::timestamptz") {
            ok(moment) => assert(
                db.queryOne[Bool]("SELECT {moment}::timestamptz = {text}::text::timestamptz")?,
            )
            err(error) => assert(error.kind == sql.ErrorKind.Decode, "{error}")
        }
    }
    let ends = time.DateTime {
        year: 9999
        month: 12
        day: 31
        hour: 23
        minute: 59
        second: 59
        nanosecond: 500000000
    }
    assert(db.queryOne[String]("SELECT {ends}::timestamptz")? == "{ends}")
    let list =
        db.queryOne[Array[String]](
            "SELECT ARRAY['infinity', '0044-03-15 BC', '9999-12-31']::timestamp[]",
        )?
    console.println("{list}")
}
"#;

const TIMES_READ: &str = "\
4713-01-01 00:00:00+00 BC | 4713-01-01 00:00:00 BC | 4713-01-01 BC
0044-03-15 12:00:00.25+00 BC | 0044-03-15 12:00:00.25 BC | 0044-03-15 BC
0001-01-01T00:00:00Z | 0001-01-01T00:00:00Z | 0001-01-01
1000-01-01T00:00:00Z | 1000-01-01T00:00:00Z | 1000-01-01
1969-12-31T23:59:59.999999Z | 1969-12-31T23:59:59.999999Z | 1969-12-31
2025-12-25T10:20:30.5Z | 2025-12-25T10:20:30.5Z | 2025-12-25
2262-01-01T00:00:00Z | 2262-01-01T00:00:00Z | 2262-01-01
9999-12-31T23:59:59.5Z | 9999-12-31T23:59:59.5Z | 9999-12-31
10000-01-01 00:00:00.000001+00 | 10000-01-01 00:00:00.000001 | 10000-01-01
294276-12-31 23:59:59.999999+00 | 294276-12-31 23:59:59.999999 | 294276-12-31
infinity | infinity | infinity
-infinity | -infinity | -infinity
[infinity, 0044-03-15 00:00:00 BC, 9999-12-31T00:00:00Z]
";

/// A statement that a cancel or a deadline cut ends in the server too, which
/// would go on with it for an hour, and lets go of what its transaction held.
/// Each server has its `STATEMENTS`, `NAP` and `NAPS`.
const STOPS: &str = r#"
import std.env
import std.sql
import std.time

/// Waits until the server runs, or no longer runs, a statement with `mark`.
fn until(db: sql.Database, mark: String, running: Bool): !sql.SqlError {
    for {
        let count = db.queryOne[Int](
            "SELECT count(*) FROM STATEMENTS LIKE {"%{mark}%"}",
        )?
        if (count > 0) == running {
            return
        }
        time.sleep(time.milliseconds(5))
    }
}

fn ended(db: sql.Database, mark: String) {
    // A cap for a server that goes on.
    match within time.minutes(2) { until(db, mark, false).isOk() } {
        ok(asked) => assert(asked, "the server did not answer")
        err(_) => panic("the server goes on with `{mark}`")
    }
}

fn reads(db: sql.Database): !sql.SqlError {
    for row in db.rows[String]("NAPS /* by rows */")? {
        _ = row?
    }
}

fn main(): !sql.SqlError {
    let url = env.get("DATABASE_URL") ?? ""
    let (db, watch) = (sql.open(url)?, sql.open(url)?)
    _ = watch.execute("DROP TABLE IF EXISTS stops")?
    _ = watch.execute("CREATE TABLE stops (v INT)")?
    _ = watch.execute("INSERT INTO stops VALUES (1)")?

    let job = spawn db.transaction((tx): !sql.SqlError {
        _ = tx.execute("UPDATE stops SET v = 2")?
        _ = tx.execute("NAP /* by execute */")?
    })
    until(watch, "by execute", true)?
    job.cancel()
    ended(watch, "by execute")
    // The row is free, with what it had.
    assert(watch.execute("UPDATE stops SET v = v + 10")?.affected == 1)
    assert(watch.queryOne[Int]("SELECT v FROM stops")? == 11)

    let query = spawn db.query[String]("NAP /* by query */")
    until(watch, "by query", true)?
    query.cancel()
    ended(watch, "by query")

    // Time is what is under test: a deadline cuts it.
    assert((within time.seconds(1) { reads(db).isOk() }).isErr())
    ended(watch, "by rows")

    // The statements after the one that was cut do not run.
    let text = spawn db.execute("NAP /* by text */; UPDATE stops SET v = 100")
    until(watch, "by text", true)?
    text.cancel()
    ended(watch, "by text")
    ended(watch, "SET v = 100")
    assert(watch.queryOne[Int]("SELECT v FROM stops")? == 11)

    assert(db.queryOne[Int]("SELECT 7")? == 7)
    _ = watch.execute("DROP TABLE stops")?
    db.close()
    watch.close()
}
"#;

/// MySQL ends no connection but the one that was cut, on a server that keeps
/// the words that connections give. A relay gives the driver the number of
/// another connection of its account, with or without attributes. That one
/// waits for a lock, so what it answers says whether it was spared.
const SPARES: &str = r#"
import std.env
import std.net
import std.sql
import std.sync
import std.time
import std.url

fn take(stream: net.Stream, count: Int): Array[Byte]? {
    var out: Array[Byte] = []
    for out.length() < count {
        match stream.read(count - out.length()) {
            ok(some(bytes)) => out.extend(bytes)
            _ => return none
        }
    }
    out
}

/// The next packet, with its head.
fn packet(stream: net.Stream): Array[Byte]? {
    let head = take(stream, 4)?
    let length = Int(head[0]) + Int(head[1]) * 256 + Int(head[2]) * 65536
    head.concat(take(stream, length)?)
}

/// What the server says, until it hangs up: the client then hangs up too, which
/// ends the read that waits for it, as a close here would not.
fn back(server: net.Stream, client: net.Stream) {
    for {
        match server.read() {
            ok(some(bytes)) => if client.writeBytes(bytes).isErr() {
                break
            }
            _ => break
        }
    }
    _ = client.closeWrite()
}

/// Passes a connection on, with its greeting and each packet of the client
/// as these leave them.
fn passes(
    client: net.Stream,
    at: url.Url,
    greeting: fn(Array[Byte]): Array[Byte],
    sent: fn(Array[Byte]): Array[Byte],
): !net.NetError {
    let server = net.connect(at.host, at.port ?? 3306)?
    client.writeBytes(greeting(packet(server) ?? []))?
    let backwards = spawn back(server, client)
    for {
        match packet(client) {
            some(whole) => server.writeBytes(sent(whole))?
            none => break
        }
    }
    backwards.cancel()
    _ = server.close()
    _ = client.close()
}

/// Where the number of the connection is in a greeting, after its version.
fn numberAt(greeting: Array[Byte]): Int {
    var at = 5
    for greeting[at] != Byte(0u8) {
        at += 1
    }
    at + 1
}

fn numbered(greeting: Array[Byte], id: Int): Array[Byte] {
    var out = greeting
    let at = numberAt(greeting)
    for index in 0..4 {
        out[at + index] = Byte(UInt8.wrapping(id >> (index * 8)))
    }
    out
}

/// A server that takes no attributes: the fifth bit of the third byte.
fn without(greeting: Array[Byte]): Array[Byte] {
    var out = greeting
    let at = numberAt(greeting) + 18
    out[at] = Byte(UInt8.wrapping(Int(out[at]) & 0xef))
    out
}

fn through(at: url.Url, listener: net.Listener): String {
    let place = "@{at.host}:{at.port ?? 3306}/"
    let text = env.get("DATABASE_URL") ?? ""
    assert(text.contains(place), "a URL with no {place}")
    text.replace(place, "@127.0.0.1:{listener.address().port}/")
}

fn waits(db: sql.Database, lock: String): Int ! sql.SqlError {
    db.queryOne[Int](sql.raw("SELECT get_lock('{lock}', 3600)"))?
}

type Seen = {
    id: Int
}

/// The connection that waits for a lock, once it does.
fn waiting(watch: sql.Database, lock: String): Seen ! sql.SqlError {
    for {
        let found = watch.query[Seen](
            "SELECT id FROM information_schema.processlist WHERE state = 'User lock' AND info LIKE {"%{lock}%"}",
        )?
        match found.first() {
            some(seen) => return seen
            none => time.sleep(time.milliseconds(5))
        }
    }
}

/// Whether the second connection sent the request to the server.
fn asks(listener: net.Listener, at: url.Url): Bool ! net.NetError {
    let did = sync.Atomic(false)
    let edit = (whole: Array[Byte]): Array[Byte] {
        let text = String.fromBytes(whole.slice(5, whole.length()) ?? []) ?? ""
        if text.startsWith("SET @tondo") {
            did.store(true)
        }
        whole
    }
    passes(listener.accept()?, at, greeting => greeting, edit)?
    did.load()
}

/// Cuts a statement whose connection the relay calls by the number
/// of the one that waits in `other`, which then has to get its lock. Says
/// whether anything was asked, as the driver gives it a second and a busy
/// machine may take longer.
fn cuts(watch: sql.Database, at: url.Url, other: sql.Database, whose: String): Bool ! (net.NetError | sql.SqlError) {
    // The connections of the round before may still hold them as they end.
    assert(watch.queryOne[Int]("SELECT get_lock('other', 600) + get_lock('mine', 600)")? == 2)
    let spared = spawn waits(other, "other")
    let seen = waiting(watch, "other")?
    let listener = net.listen("127.0.0.1", 0)?
    let db = spawn sql.open(through(at, listener), connections: 1)
    let first = listener.accept()?
    let mine = spawn passes(first, at, greeting => numbered(greeting, seen.id), whole => whole)
    let cut = spawn waits(db.wait()?, "mine")
    _ = waiting(watch, "mine")?
    let asking = spawn asks(listener, at)
    cut.cancel()
    // Nothing comes after the cut: where nothing was asked, nobody waits for it.
    listener.close()
    let did = asking.wait() ?? false
    _ = mine.wait()
    _ = watch.queryOne[Int]("SELECT release_lock('other') + release_lock('mine')")?
    match spared.wait() {
        ok(got) => assert(got == 1, "{whose}: {got}")
        // `check` runs a program again for some words, as those of this error.
        err(_) => panic("{whose} was ended too")
    }
    did
}

fn spares(watch: sql.Database, at: url.Url, other: sql.Database, whose: String): !(net.NetError | sql.SqlError) {
    for not cuts(watch, at, other, whose)? {}
}

fn main(): !(net.NetError | sql.SqlError | url.UrlError) {
    let text = env.get("DATABASE_URL") ?? ""
    let at = url.parse(text)?
    let watch = sql.open(text, connections: 1)?
    assert(watch.queryOne[Int]("SELECT @@performance_schema")? == 1, "a server that keeps no words")

    let same = sql.open(text, connections: 1)?
    spares(watch, at, same, "another client")?
    same.close()

    let listener = net.listen("127.0.0.1", 0)?
    let opening = spawn sql.open(through(at, listener), connections: 1)
    let relay = spawn passes(listener.accept()?, at, without, whole => whole)
    let plain = opening.wait()?
    spares(watch, at, plain, "a client with no attributes")?
    plain.close()
    _ = relay.wait()
    listener.close()

    watch.close()
}
"#;

#[test]
fn postgres() {
    check("postgres", "TONDO_TEST_POSTGRES", PROGRAM, EXPECTED);
    check("postgres-ends", "TONDO_TEST_POSTGRES", ENDS, "");
    check("postgres-fails", "TONDO_TEST_POSTGRES", FAILS, "");
    check("postgres-rows", "TONDO_TEST_POSTGRES", ROWS, ROWS_GIVEN);
    check("postgres-times", "TONDO_TEST_POSTGRES", TIMES, TIMES_READ);
    let stops = STOPS
        .replace("STATEMENTS", "pg_stat_activity WHERE state = 'active' AND pid <> pg_backend_pid() AND query")
        .replace("NAPS", "SELECT pg_sleep(n * 3600)::text FROM generate_series(0, 1) AS n")
        .replace("NAP", "SELECT pg_sleep(3600)::text");
    check("postgres-stops", "TONDO_TEST_POSTGRES", &stops, "");
}

#[test]
fn mysql() {
    check("mysql", "TONDO_TEST_MYSQL", PROGRAM, EXPECTED);
    check("mysql-ends", "TONDO_TEST_MYSQL", ENDS, "");
    check("mysql-fails", "TONDO_TEST_MYSQL", FAILS, "");
    check("mysql-rows", "TONDO_TEST_MYSQL", ROWS_MYSQL, ROWS_MYSQL_GIVEN);
    let stops = STOPS
        .replace("STATEMENTS", "information_schema.processlist WHERE id <> connection_id() AND info")
        .replace("NAPS", "SELECT concat(sleep(n * 3600)) FROM (SELECT 0 AS n UNION SELECT 1) AS naps")
        .replace("NAP", "SELECT concat(sleep(3600))");
    check("mysql-stops", "TONDO_TEST_MYSQL", &stops, "");
    check("mysql-spares", "TONDO_TEST_MYSQL", SPARES, "");
}

/// SQLite in the orders of the tasks: who waits for a lock, and for whom.
const ORDERS: &str = r#"
import std.env
import std.fs
import std.io
import std.net
import std.process
import std.sql
import std.sync
import std.tasks
import std.testing
import std.time

fn newDir(): String {
    fs.createTemporaryDirectory() ?? panic("no directory")
}

/// Its limit is real time, so only a hang is that long.
fn opened(dir: String, wal: Bool = false): sql.Database ! sql.SqlError {
    let db = sql.open("sqlite:{dir}/o.db", connections: 1)?
    _ = db.execute("PRAGMA busy_timeout = 600000")?
    _ = db.execute("PRAGMA synchronous = OFF")?
    if wal {
        _ = db.query[String]("PRAGMA journal_mode = WAL")?
    }
    _ = db.execute("CREATE TABLE IF NOT EXISTS t (v INTEGER)")?
    db
}

fn adds(db: sql.Database, value: Int): !sql.SqlError {
    db.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO t VALUES ({value})")?
            _ = tx.queryOne[Int]("SELECT count(*) FROM t")?
        },
    )?
}

fn count(db: sql.Database): Int ! sql.SqlError {
    db.queryOne[Int]("SELECT count(*) FROM t")?
}

fn write(wal: Bool): !sql.SqlError {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at, wal: wal)?, opened(at, wal: wal)?)
    let first = spawn adds(one, 1)
    let second = spawn adds(other, 2)
    first.wait()?
    second.wait()?
    assert(count(one)? == 2)
}

test twoWriters { write(false)? }

test twoWritersInWal { write(true)? }

fn points(db: sql.Database): !sql.SqlError {
    _ = db.execute("PRAGMA wal_checkpoint(TRUNCATE)")?
}

test aCheckpointBehindAReader {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at, wal: true)?, opened(at, wal: true)?)
    _ = one.execute("INSERT INTO t VALUES (1)")?
    let reader =
        spawn one.transaction(
            (tx): !sql.SqlError {
                _ = tx.queryOne[Int]("SELECT count(*) FROM t")?
                _ = tx.queryOne[Int]("SELECT count(*) FROM t")?
            },
        )
    let point = spawn points(other)
    reader.wait()?
    point.wait()?
}

/// The file of `dir`, attached as `away`, with nothing waiting for the disk.
fn attached(db: sql.Database, dir: String, options: String = ""): !sql.SqlError {
    _ = db.execute(sql.raw("ATTACH 'file:{dir}/o.db{options}' AS away"))?
    _ = db.execute("PRAGMA away.synchronous = OFF")?
}

fn holdsAndAsks(
    db: sql.Database,
    has: Sender[Unit],
    go: Receiver[Unit],
): !sql.SqlError {
    db.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO main.t VALUES (1)")?
            _ = has.send(())
            _ = go.receive()
            _ = tx.execute("INSERT INTO away.t VALUES (2)")?
        },
    )?
}

/// Each has the file that the other wants, so the limit ends one, whatever goes
/// on `beside` them until they end.
fn mutualWait(beside: fn(sync.Atomic[Bool]): Unit): !sql.SqlError {
    let (a, b) = (newDir(), newDir())
    defer {
        _ = fs.remove(a, recursive: true)
        _ = fs.remove(b, recursive: true)
    }
    let (one, other) = (opened(a)?, opened(b)?)
    attached(one, b)?
    attached(other, a)?
    for db in [one, other] {
        _ = db.execute("PRAGMA busy_timeout = 50")?
    }
    let stop = sync.Atomic(false)
    let goes = spawn beside(stop)
    let (iHave, itHas) = channel[Unit](1)
    let (heHas, youHave) = channel[Unit](1)
    let first = spawn holdsAndAsks(one, iHave, youHave)
    let second = spawn holdsAndAsks(other, heHas, itHas)
    let ends = [first.wait().isErr(), second.wait().isErr()]
    stop.store(true)
    goes.wait()
    assert(ends.contains(true))
}

test mutualWaitAlone { mutualWait((_stop) {})? }

test mutualWaitBesideATicker {
    mutualWait(
        (stop) {
            for not stop.load() {
                time.sleep(time.milliseconds(1))
            }
        },
    )?
}

test mutualWaitBesideASpinner {
    mutualWait(
        (stop) {
            for not stop.load() {
                tasks.checkpoint()
            }
        },
    )?
}

/// A statement that waits as its test ends does not count as left there, as its
/// limit ends it.
test aStatementLeftWaiting {
    let (iHave, itHas) = channel[Unit](1)
    spawn detached refusesAnother(iHave)
    _ = itHas.receive()
}

/// Has the file until another connection is refused it.
fn refusesAnother(has: Sender[Unit]) {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at) ?? panic("one"), opened(at) ?? panic("other"))
    _ = other.execute("PRAGMA busy_timeout = 50")
    _ = one.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO t VALUES (1)")?
            _ = has.send(())
            _ = adds(other, 2)
        },
    )
}

/// Fails in the orders where the reader finds `bad` rows, each of which another
/// order gives.
fn finds(bad: Int): !sql.SqlError {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at)?, opened(at)?)
    let writer = spawn writesTwice(one)
    let reader = spawn count(other)
    writer.wait()?
    assert(reader.wait()? != bad)
}

fn writesTwice(db: sql.Database): !sql.SqlError {
    _ = db.execute("INSERT INTO t VALUES (1)")?
    _ = db.execute("INSERT INTO t VALUES (2)")?
}

test findsNone { finds(0)? }

test findsOne { finds(1)? }

test findsBoth { finds(2)? }

fn sets(flag: sync.Atomic[Bool], after: time.Duration) {
    time.sleep(after)
    flag.store(true)
}

/// Has the file past the limit of whoever waits for it.
fn sleepsWithIt(db: sql.Database, woke: sync.Atomic[Bool]): !sql.SqlError {
    defer woke.store(true)
    db.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO t VALUES (9)")?
            time.sleep(time.hours(1))
        },
    )?
}

/// While a task can run, time goes on to the timer before the limit and to the
/// one after it, which wakes the holder.
test aLimitBetweenTwoTimers {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at)?, opened(at)?)
    let (early, woke) = (sync.Atomic(false), sync.Atomic(false))
    let sleeper = spawn sets(early, time.seconds(1))
    let holder = spawn sleepsWithIt(one, woke)
    let waiter = spawn adds(other, 1)
    for not woke.load() {
        tasks.checkpoint()
    }
    sleeper.wait()
    holder.wait()?
    waiter.wait()?
    assert(count(one)? == 2)
}

/// Does `work` in a transaction, with the file, beside another that wants it.
fn worksWithIt(work: fn(): Unit): !sql.SqlError {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at)?, opened(at)?)
    let holder =
        spawn one.transaction(
            (tx): !sql.SqlError {
                _ = tx.execute("INSERT INTO t VALUES (1)")?
                work()
                _ = tx.queryOne[Int]("SELECT count(*) FROM t")?
            },
        )
    let waiter = spawn adds(other, 2)
    holder.wait()?
    waiter.wait()?
    assert(count(one)? == 2)
}

/// Long enough that the order has nothing else to do meanwhile.
test aHolderThatWaitsForAChild {
    worksWithIt(() { _ = process.command("sleep", "0.2").output() ?? panic("no sleep") })?
}

fn answers(listener: net.Listener) {
    let caller = listener.accept() ?? panic("nobody came")
    _ = caller.write("hi\n")
    _ = caller.close()
}

test aHolderThatWaitsForASocket {
    let listener = net.listen("127.0.0.1", 0) ?? panic("no port")
    let port = listener.address().port
    let server = spawn answers(listener)
    worksWithIt(
        () {
            let caller = net.connect("127.0.0.1", port) ?? panic("no server")
            assert((caller.readLine() ?? panic("nothing")) == "hi")
        },
    )?
    server.wait()
}

/// Between the socket's address and its listening, an order may move the clock.
test aHolderThatListens {
    worksWithIt(() { _ = (net.listen("127.0.0.1", 0) ?? panic("no port")).close() })?
}

/// The time that an order jumps for another is not the limit's.
test aHolderThatSleepsBesideALongerTimer {
    let far = spawn time.sleep(time.hours(1))
    worksWithIt(() => time.sleep(time.milliseconds(1)))?
    far.wait()
}

/// A task that sleeps goes on by itself, however long.
test aHolderThatSleepsPastTheLimit { worksWithIt(() => time.sleep(time.hours(1)))? }

/// A virtual clock has nothing to do with a limit: neither of the waiter's own
/// nor of a holder that only that clock would wake, whose wait then ends as busy
/// as in a plain run.
test aVirtualClockAndAHolderOutside {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at)?, opened(at)?)
    let has = sync.Atomic(false)
    let holder =
        spawn one.transaction(
            (tx): !sql.SqlError {
                _ = tx.execute("INSERT INTO t VALUES (1)")?
                has.store(true)
                time.sleep(time.milliseconds(100))
                _ = tx.queryOne[Int]("SELECT count(*) FROM t")?
            },
        )
    for not has.load() {
        time.sleep(time.milliseconds(1))
    }
    testing.withVirtualTime((_clock): !sql.SqlError { adds(other, 2)? })?
    holder.wait()?
    assert(count(one)? == 2)
}

test aVirtualClockAndAHolderOfIt {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at)?, opened(at)?)
    _ = other.execute("PRAGMA busy_timeout = 50")?
    testing.withVirtualTime(
        (_clock): !sql.SqlError {
            one.transaction(
                (tx): !sql.SqlError {
                    _ = tx.execute("INSERT INTO t VALUES (1)")?
                    let late = spawn adds(other, 2)
                    time.sleep(time.milliseconds(1))
                    assert(late.wait().isErr())
                },
            )?
        },
    )?
}

/// One statement waits first for a lock that no transaction explains, which holds the
/// clock of the order while another task sleeps, and then for a holder that waits
/// for a child.
test aWaitOfBothKinds {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other, keeps) = (opened(at)?, opened(at)?, opened(at)?)
    _ = keeps.query[String]("PRAGMA locking_mode = EXCLUSIVE")?
    _ = keeps.execute("INSERT INTO t VALUES (0)")?
    let waiter = spawn adds(other, 2)
    time.sleep(time.milliseconds(1))
    time.sleep(time.milliseconds(30))
    keeps.close()
    one.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO t VALUES (1)")?
            _ = process.command("sleep", "0.2").output() ?? panic("no sleep")
        },
    )?
    waiter.wait()?
    assert(count(one)? == 3)
}

/// The limit comes all the same, at its real time, which here ends the wait of
/// the child too.
test aHolderThatWaitsForAChildWithoutEnd {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at)?, opened(at)?)
    _ = other.execute("PRAGMA busy_timeout = 100")?
    let child =
        process.command("cat").stdin(process.Input.Pipe).stdout(process.Output.Pipe).start() ?? panic("no cat")
    let (told, says) = (child.stdin(), child.stdout())
    let (iHave, itHas) = channel[Unit](1)
    let holder =
        spawn one.transaction(
            (tx): !sql.SqlError {
                _ = tx.execute("INSERT INTO t VALUES (1)")?
                _ = iHave.send(())
                _ = says.readLine()
            },
        )
    _ = itHas.receive()
    assert(adds(other, 2).isErr())
    _ = told.close()
    holder.wait()?
    _ = child.wait()
}

/// Two that attach one cache, behind the lock of a third that has its own.
test aCacheThatTwoShare {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let third = opened(at)?
    let one = sql.open("sqlite::memory:", connections: 1)?
    let other = sql.open("sqlite::memory:", connections: 1)?
    for db in [one, other] {
        attached(db, at, options: "?cache=shared")?
    }
    let holder = spawn adds(third, 1)
    let first = spawn adds(one, 2)
    let second = spawn adds(other, 3)
    holder.wait()?
    let done = [first.wait(), second.wait()].filter(end => end.isOk()).length()
    assert(count(third)? == 1 + done)
}

/// A text attaches the cache and then waits, with its lock.
test aCacheAttachedByTheTextThatWaits {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let (one, other) = (opened(at)?, sql.open("sqlite::memory:", connections: 1)?)
    _ = other.execute("PRAGMA busy_timeout = 50")?
    one.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO t VALUES (1)")?
            let late =
                other.execute(
                    sql.raw("ATTACH 'file:{at}/o.db?cache=shared' AS away; INSERT INTO away.t VALUES (2)"),
                )
            assert(late.isErr())
        },
    )?
    // As `attached` says: a commit waits for no disk, which a busy machine has late.
    _ = other.execute("PRAGMA away.synchronous = OFF")?
    _ = other.execute("INSERT INTO away.t VALUES (3)")?
    assert(count(one)? == 2)
}

fn released(told: io.Writer) {
    _ = told.writeLine("go")
}

fn heldByAnotherProcess(at: String): process.Process {
    let holds = env.get("HOLDS") ?? panic("no program")
    let other =
        process.command(holds, "{at}/o.db")
            .stdin(process.Input.Pipe)
            .stdout(process.Output.Pipe)
            .start() ??
            panic("it does not start")
    assert((other.stdout().readLine() ?? panic("nothing")) == "held")
    other
}

/// Another process has the file, and lets go of it when a task here says so,
/// while this program is in a transaction of another file.
test theLockOfAnotherProcess {
    let (at, far) = (newDir(), newDir())
    defer {
        _ = fs.remove(at, recursive: true)
        _ = fs.remove(far, recursive: true)
    }
    let (one, idle, apart) = (opened(at)?, opened(at)?, opened(far)?)
    assert(count(idle)? == 0)
    let other = heldByAnotherProcess(at)
    let told = other.stdin()
    apart.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO t VALUES (1)")?
            let added = spawn adds(one, 1)
            let goes = spawn released(told)
            added.wait()?
            goes.wait()
        },
    )?
    assert(count(one)? == 1)
    _ = other.wait()
}

/// A local WAL reader has the file open but the writer is another
/// process. No statement here ends to announce that it let go.
test aReaderBesideAnotherProcess {
    let at = newDir()
    defer { _ = fs.remove(at, recursive: true) }
    let one = opened(at, wal: true)?
    let reader = opened(at, wal: true)?
    let other = heldByAnotherProcess(at)
    let told = other.stdin()
    reader.transaction(
        (tx): !sql.SqlError {
            assert(tx.queryOne[Int]("SELECT count(*) FROM t")? == 0)
            let goes = spawn releaseSoon(told)
            let added = within time.seconds(3) { _ = adds(one, 1) }
            goes.wait()
            assert(added.isOk())
        },
    )?
    _ = other.wait()
    assert(count(one)? == 1)
}

fn releaseSoon(told: io.Writer) {
    time.sleep(time.milliseconds(50))
    released(told)
}
"#;

/// Has the file of its argument until it is told to let go.
const HOLDS: &str = r#"
import std.console
import std.env
import std.sql

fn main(): !sql.SqlError {
    let db = sql.open("sqlite:{env.args()[0]}", connections: 1)?
    _ = db.execute("PRAGMA synchronous = OFF")?
    db.transaction(
        (tx): !sql.SqlError {
            _ = tx.execute("INSERT INTO t VALUES (0)")?
            _ = tx.execute("DELETE FROM t")?
            console.println("held")
            _ = console.readLine()
        },
    )?
}
"#;

/// An order of the tasks is the same twice with SQLite, whose statements run in
/// place: as many orders are found each time, and none is cut short by a thread
/// of the host. What waits for a lock of the program's gives way, so none hangs.
#[test]
fn sqlite_has_the_same_orders_twice() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sql-orders");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("tondo.toml"), "[package]\nname = \"app\"\n").unwrap();
    std::fs::write(dir.join("src/main.to"), HOLDS).unwrap();
    std::fs::write(dir.join("src/main_test.to"), ORDERS).unwrap();
    let ends = |arguments: &[&str], well: bool| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        let output = command.args(arguments).env("HOLDS", dir.join("holds")).current_dir(&dir).output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success() == well, "{arguments:?}: {stdout}{stderr}");
        stdout.into_owned()
    };
    let tondo = |arguments: &[&str]| ends(arguments, true);
    tondo(&["build", ".", "--output", "holds"]);
    // The tests are built once, before several run at the same time.
    tondo(&["test", "--filter", "twoWriters"]);
    let all = |test: &str, most: &str| tondo(&["test", "--filter", test, "--schedules", most]);
    let same = ["twoWriters", "aCheckpointBehindAReader", "aHolderThatSleeps"];
    std::thread::scope(|scope| {
        for test in same {
            scope.spawn(move || {
                let [one, other] = [(); 2].map(|()| {
                    let found = all(test, "all:60");
                    found.lines().filter(|line| line.contains(" orders")).map(str::to_owned).collect::<Vec<_>>()
                });
                assert!(!one.is_empty() && one == other, "{one:?} and then {other:?}");
            });
        }
        scope.spawn(|| all("aLimitBetweenTwoTimers", "all:60"));
        scope.spawn(|| all("aHolderThatListens", "all:60"));
        scope.spawn(|| all("aHolderThatWaits", "all:20"));
        scope.spawn(|| all("aVirtualClock", "all:60"));
        scope.spawn(|| all("aWaitOfBothKinds", "all:12"));
        scope.spawn(|| all("mutualWait", "all:4"));
        scope.spawn(|| all("aStatementLeftWaiting", "all:4"));
        scope.spawn(|| tondo(&["test", "--filter", "aStatementLeftWaiting", "--schedules", "3", "--seed", "1"]));
        // Another order fails, found each time, and so does its command.
        for test in ["findsNone", "findsOne", "findsBoth"] {
            let fails = |schedules: &str| ends(&["test", "--filter", test, "--schedules", schedules], false);
            scope.spawn(move || {
                let found = fails("all:60");
                let order = found.split_whitespace().find(|word| word.starts_with("at:")).expect(&found);
                assert!(fails(order).contains("assertion-failed"), "{test} in {order}");
            });
        }
        // Of these the orders are not the same twice: what waits is the machine's.
        scope.spawn(|| all("aCache", "all:6"));
        scope.spawn(|| all("theLockOfAnotherProcess", "all:6"));
        scope.spawn(|| tondo(&["test", "--filter", "aReaderBesideAnotherProcess", "--schedules", "3", "--seed", "1"]));
    });
}
