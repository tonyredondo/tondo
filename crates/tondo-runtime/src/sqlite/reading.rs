//! A connection of SQLite and the one read it may keep open between two
//! calls. All the `unsafe` of such a read is here, and its fields are
//! private: what makes it sound is in this file.

use rusqlite::{CachedStatement, Connection, Result, Row, Statement};
use std::rc::Rc;

/// A connection, and the read that is open on it, if any.
pub(super) struct Shared {
    /// Before `db`, so it is let go first.
    open: Option<Box<Open>>,
    /// Behind a pointer, as an open statement refers to it while this value
    /// is moved or borrowed whole. Nothing here borrows it as `&mut` while
    /// one is open.
    db: Rc<Connection>,
}

// SAFETY: what is not `Send` here is the statement, which holds a pointer of
// SQLite and a reference to the connection, and the two counts of the
// connection, neither atomic. All of them are in this one value and none is
// given out, so they go from a thread to another together, and the lock that
// lends the value orders their uses. SQLite lets a connection and its
// statements change threads as long as one thread uses them at a time
// (`SQLITE_OPEN_NOMUTEX`, in a build with `SQLITE_THREADSAFE=1`).
unsafe impl Send for Shared {}

struct Open {
    /// `'static` stands for "as long as `db`", which is why it is private and
    /// declared before it: it is let go first.
    statement: CachedStatement<'static>,
    /// Keeps what `statement` refers to alive, and where it is.
    _db: Rc<Connection>,
}

impl Drop for Open {
    /// A statement goes back to the cache as it is, and one in the middle of
    /// its rows would keep its lock and refuse new parameters. Letting go of
    /// its rows resets it.
    fn drop(&mut self) {
        drop(self.statement.raw_query());
    }
}

impl Shared {
    pub(super) fn new(db: Connection) -> Self {
        Self { open: None, db: Rc::new(db) }
    }

    /// The connection, for any other statement: the only way to it, so none
    /// runs beside an open read, which is closed here. An interrupt of SQLite
    /// ends whatever runs on the connection, and one that came to that read
    /// is forgotten once nothing does.
    pub(super) fn alone(&mut self) -> &Connection {
        self.close();
        &self.db
    }

    /// The same, to change what the connection calls.
    pub(super) fn alone_whole(&mut self) -> &mut Connection {
        self.close();
        Rc::get_mut(&mut self.db).expect("no read is open")
    }

    /// Whether no transaction is open, which an open read does not change.
    pub(super) fn is_autocommit(&self) -> bool {
        self.db.is_autocommit()
    }

    pub(super) fn interrupter(&self) -> rusqlite::InterruptHandle {
        self.db.get_interrupt_handle()
    }

    /// Opens a read, once `ready` has seen its statement and given it its
    /// parameters, in place of the one that was open.
    pub(super) fn open(&mut self, sql: &str, ready: impl FnOnce(&mut Statement<'_>) -> Result<()>) -> Result<()> {
        self.close();
        let db = Rc::clone(&self.db);
        // SAFETY: `Open` holds `db` beside the statement and lets go of the
        // statement first, so the connection lives, at the same address, for
        // as long as this reference is used. An `Rc` gives no `&mut` while
        // it has another count, as `self.db` is here.
        let lasting: &'static Connection = unsafe { &*Rc::as_ptr(&db) };
        let mut open = Box::new(Open { statement: lasting.prepare_cached(sql)?, _db: db });
        ready(&mut open.statement)?;
        self.open = Some(open);
        Ok(())
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Gives `take` each row until it asks to stop, by `false`, after which
    /// the read stays open at the next one. It is closed after the last row
    /// and by an error.
    pub(super) fn read(&mut self, mut take: impl FnMut(&Row<'_>) -> Result<bool>) -> Result<()> {
        let Some(mut open) = self.open.take() else { return Ok(()) };
        let mut rows = open.statement.raw_query();
        while let Some(row) = rows.next()? {
            if !take(row)? {
                // Letting go of the rows would reset the statement. They hold
                // nothing but a reference to it, and `raw_query` gives new
                // ones that go on where it is.
                std::mem::forget(rows);
                self.open = Some(open);
                return Ok(());
            }
        }
        Ok(())
    }

    pub(super) fn close(&mut self) {
        self.open = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NUMBERS: &str =
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 10) SELECT x FROM n";

    fn shared() -> Shared {
        Shared::new(Connection::open_in_memory().unwrap())
    }

    fn some(db: &mut Shared, count: usize) -> Result<Vec<i64>> {
        let mut out = Vec::new();
        db.read(|row| {
            out.push(row.get(0)?);
            Ok(out.len() < count)
        })?;
        Ok(out)
    }

    /// Each part is read by another thread, which moves the connection too.
    #[test]
    fn a_read_goes_on_in_another_thread_where_it_was() -> Result<()> {
        let mut db = shared();
        db.open(NUMBERS, |_| Ok(()))?;
        let mut all = Vec::new();
        while db.is_open() {
            let (back, part) = std::thread::spawn(move || {
                let part = some(&mut db, 3);
                (db, part)
            })
            .join()
            .unwrap();
            db = back;
            all.push(part?);
        }
        assert_eq!(all, [vec![1, 2, 3], vec![4, 5, 6], vec![7, 8, 9], vec![10]]);
        Ok(())
    }

    /// Closed in the middle, its statement is as new in the cache, and the
    /// table is free of its lock.
    #[test]
    fn a_read_closed_in_the_middle_leaves_nothing() -> Result<()> {
        let mut db = shared();
        db.alone().execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1), (2), (3)")?;
        for _ in 0..2 {
            db.open("SELECT x FROM t WHERE x >= ?", |statement| statement.raw_bind_parameter(1, 1))?;
            assert_eq!(some(&mut db, 1)?, [1]);
            assert!(db.db.is_busy());
            db.close();
            assert!(!db.db.is_busy());
        }
        db.alone().execute_batch("DROP TABLE t")
    }

    /// An interrupt that comes while a read is paused stays with the
    /// connection until nothing runs on it: it ends that read, and not the
    /// statement that comes in its place.
    #[test]
    fn an_interrupt_ends_the_read_and_not_what_follows() -> Result<()> {
        let mut db = shared();
        let interrupted =
            |error: rusqlite::Error| error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted);
        db.open(NUMBERS, |_| Ok(()))?;
        assert_eq!(some(&mut db, 1)?, [1]);
        db.interrupter().interrupt();
        assert!(some(&mut db, 1).is_err_and(interrupted) && !db.is_open());
        db.open(NUMBERS, |_| Ok(()))?;
        assert_eq!(some(&mut db, 1)?, [1]);
        db.interrupter().interrupt();
        assert_eq!(db.alone().query_row("SELECT 1", [], |row| row.get::<_, i64>(0))?, 1);
        assert!(!db.is_open());
        Ok(())
    }

    /// Let go of whole, as when the program ends with a read open: the
    /// statement goes first, and the file is free after.
    #[test]
    fn a_connection_let_go_in_a_read_closes() -> Result<()> {
        let file = std::env::temp_dir().join(format!("tondo-reading-{}", std::process::id()));
        let mut db = Shared::new(Connection::open(&file)?);
        db.alone().execute_batch("PRAGMA synchronous = OFF; CREATE TABLE t(x); INSERT INTO t VALUES (1), (2)")?;
        db.open("SELECT x FROM t", |_| Ok(()))?;
        assert_eq!(some(&mut db, 1)?, [1]);
        drop(db);
        let other = Connection::open(&file)?;
        let written = other.execute_batch("PRAGMA synchronous = OFF; DROP TABLE t");
        std::fs::remove_file(&file).unwrap();
        written
    }
}
