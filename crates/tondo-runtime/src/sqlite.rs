//! The SQLite of `std.sql` (standard library 14.37): the C library, built
//! into the runtime, behind a connection whose statements run on the host's
//! threads, with prepared statements kept. Parameters and rows cross as bytes, a
//! tag and a value each: 0 null, 1 an integer, 2 a float, 3 text, 4 bytes.

use super::native::{self, NativeObject};
use super::{ArrayHeader, Str};
use crate::array_items;
use crate::tasks::Wait;
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::hooks::{Action, AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

mod orders;
mod reading;

fn text(s: *const Str) -> String {
    unsafe { crate::str_text(&s) }.to_owned()
}

/// A connection, until it is closed, or why there is none.
enum Database {
    Open(Mutex<Option<Connection>>, Stop),
    Failed(String),
}

/// How a run is asked to stop by the task that waits for it, while the run
/// holds the connection.
struct Stop {
    runs: Arc<Runs>,
    handle: rusqlite::InterruptHandle,
}

struct Runs {
    /// Held to look at the numbers and act on them, and never while a run
    /// goes on: `sqlite3_interrupt` stops whatever runs on the connection,
    /// so no run starts or ends between a look that finds one and that call.
    numbers: Mutex<Numbers>,
    /// Whether the run that is on was asked to stop.
    stopped: AtomicBool,
    /// Tells a run that waits for a lock that it was.
    asked: Condvar,
    /// Whether the run was stopped in such a wait. It has no lock, so it fails
    /// by itself and changes nothing of the transaction, which an interrupt
    /// would undo.
    gave_up: AtomicBool,
    /// How long a run waits for a lock in all, in milliseconds.
    patience: AtomicU64,
    /// Whether the program set another time, with `PRAGMA busy_timeout`, which
    /// puts SQLite's own wait in the place of ours.
    timed: AtomicBool,
    /// The connection, when its statements run in place, in an order of the
    /// tasks (`orders`).
    here: AtomicPtr<rusqlite::ffi::sqlite3>,
    patience_here: Mutex<orders::Patience>,
    /// Whether SQLite last asked for a lock where the task could stop.
    #[cfg(test)]
    waiting: AtomicBool,
}

impl Default for Runs {
    fn default() -> Self {
        Self {
            numbers: Mutex::default(),
            stopped: AtomicBool::new(false),
            asked: Condvar::new(),
            gave_up: AtomicBool::new(false),
            patience: AtomicU64::new(5000),
            timed: AtomicBool::new(false),
            here: AtomicPtr::default(),
            patience_here: Mutex::default(),
            #[cfg(test)]
            waiting: AtomicBool::new(false),
        }
    }
}

/// How long to wait before each new try of a lock, as SQLite does, in
/// milliseconds. The last stands for all that come after.
const PAUSES: [u64; 12] = [1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50, 100];

/// The numbers of runs, which start at 1.
#[derive(Default)]
struct Numbers {
    /// The run that is on, or 0.
    on: i64,
    /// The last one asked to stop, which may not have started.
    asked: i64,
    /// Only the opening of a transaction can give up a boundary's lock wait.
    boundary: bool,
    opening: bool,
    /// A task waiting for the whole run, except for its pauses for a lock.
    waiter: Option<Arc<Wait>>,
    until: Option<Instant>,
}

impl Runs {
    fn numbers(&self) -> std::sync::MutexGuard<'_, Numbers> {
        self.numbers.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn starts(&self, number: i64, boundary: bool, waiter: Option<Arc<Wait>>) {
        let mut numbers = self.numbers();
        numbers.on = number;
        numbers.boundary = boundary;
        numbers.waiter = waiter;
        self.stopped.store(numbers.asked == number, Ordering::Relaxed);
        self.gave_up.store(false, Ordering::Relaxed);
        #[cfg(test)]
        self.waiting.store(false, Ordering::Relaxed);
    }

    /// Whether the statements of the connection run in place.
    fn is_here(&self) -> bool {
        !self.here.load(Ordering::Relaxed).is_null() && !crate::tasks::current().is_null() && orders::has_the_turn(self)
    }

    /// How long to wait after `tries` pauses, nothing once they were all.
    fn pause(&self, tries: usize) -> Duration {
        let last = PAUSES[PAUSES.len() - 1];
        let waited = PAUSES.iter().take(tries).sum::<u64>() + last * tries.saturating_sub(PAUSES.len()) as u64;
        let left = self.patience.load(Ordering::Relaxed).saturating_sub(waited);
        Duration::from_millis(left.min(*PAUSES.get(tries).unwrap_or(&last)))
    }

    /// What SQLite calls after each of the `tries` of a lock that another
    /// connection has: waits, and says whether to try again.
    fn waits(&self, tries: usize) -> bool {
        let here = self.is_here();
        let mut numbers = self.numbers();
        let interruptible = numbers.on != 0 && (!numbers.boundary || numbers.opening);
        #[cfg(test)]
        self.waiting.store(interruptible, Ordering::Relaxed);
        if here {
            drop(numbers);
            let again = orders::waits(self, tries, interruptible && !crate::tasks::cleans_whole());
            if again.is_none() {
                self.gave_up.store(true, Ordering::Relaxed);
            }
            return again.unwrap_or(false);
        }
        let pause = self.pause(tries);
        if pause.is_zero() {
            return false;
        }
        // A host thread cannot consult the task. Give it the turn for
        // just this pause and wait for its answer before trying the lock.
        if interruptible && let Some(wait) = numbers.waiter.take() {
            numbers.until = Some(Instant::now() + pause);
            drop(numbers);
            Wait::fire(wait, 1);
            drop(self.asked.wait_while(self.numbers(), |n| n.waiter.is_none()).unwrap_or_else(|e| e.into_inner()));
            return !self.gave_up.load(Ordering::Relaxed);
        }
        drop(numbers);
        if crate::replay::on() {
            // A shared cache may be locked. Keep the only thread here.
            let stopped = || interruptible && !crate::tasks::cleans_whole() && crate::tasks::stops();
            let cut = stopped() || {
                std::thread::sleep(pause);
                stopped()
            };
            if cut {
                self.gave_up.store(true, Ordering::Relaxed);
                return false;
            }
            return true;
        }
        let going = |_: &mut Numbers| !self.stopped.load(Ordering::Relaxed);
        drop(self.asked.wait_timeout_while(self.numbers(), pause, going));
        let stopped = self.stopped.load(Ordering::Relaxed);
        self.gave_up.store(stopped, Ordering::Relaxed);
        !stopped
    }

    fn ends(&self) -> (bool, Option<Arc<Wait>>) {
        let mut numbers = self.numbers();
        numbers.on = 0;
        numbers.opening = false;
        self.stopped.store(false, Ordering::Relaxed);
        (self.gave_up.swap(false, Ordering::Relaxed), numbers.waiter.take())
    }

    /// Fails as a statement that SQLite interrupts does.
    fn go_on(&self) -> rusqlite::Result<()> {
        use rusqlite::ffi::{Error, SQLITE_INTERRUPT};
        // SQLite can finish a write in memory after giving up a lock
        // to spill pages. Do not start the next statement in its text.
        match self.stopped.load(Ordering::Relaxed) || self.gave_up.load(Ordering::Relaxed) {
            true => Err(rusqlite::Error::SqliteFailure(Error::new(SQLITE_INTERRUPT), None)),
            false => Ok(()),
        }
    }
}

impl Stop {
    fn ask(&self, number: i64) {
        self.ask_with(number, || crate::tasks::stalls::here(crate::tasks::stalls::Point::Ask));
    }

    /// The word that SQLite reads every so many of its steps ends a run
    /// wherever it is. The interrupt ends sooner a step that is long by
    /// itself, as a `count(*)`, and is nothing to a connection between two
    /// statements, or before the first.
    fn ask_with(&self, number: i64, between: impl FnOnce()) {
        let mut numbers = self.runs.numbers();
        numbers.asked = number;
        if numbers.on == number {
            between();
            self.runs.stopped.store(true, Ordering::Relaxed);
            self.runs.asked.notify_all();
            self.handle.interrupt();
        }
    }
}

/// How many steps SQLite takes between two looks at `Runs::stopped`.
const STEPS: i32 = 1000;

// The authorizer identifies the target at prepare time. The update hook
// then distinguishes an actual insert from an ignored row or an upsert
// that updated instead. Both callbacks run under the connection lock.
#[derive(Default)]
enum Write {
    #[default]
    None,
    Schema,
    Rows,
    Insert {
        database: String,
        table: String,
    },
}

impl Write {
    fn targets(&self, db: &str, name: &str) -> bool {
        matches!(self, Self::Insert {database, table} if database == db && table == name)
    }
}

#[derive(Default)]
struct Evidence {
    opening: bool,
    write: Write,
    last: Option<i64>,
}

impl Evidence {
    fn inserted(&mut self, db: &str, table: &str, id: i64) {
        if self.write.targets(db, table) {
            self.last = Some(id);
        }
    }

    fn done(&self, db: &rusqlite::Connection) -> (u64, Option<i64>) {
        match self.write {
            Write::None | Write::Schema => (0, None),
            Write::Rows => (db.changes(), None),
            Write::Insert { .. } => (db.changes(), self.last),
        }
    }

    fn authorize(&mut self, context: AuthContext<'_>) {
        use AuthAction::{Delete, Insert, Update};
        let database = context.database_name.unwrap_or_default();
        match context.action {
            AuthAction::Transaction { operation: rusqlite::hooks::TransactionOperation::Begin } => {
                self.opening = true;
            }
            Insert { table_name } if context.accessor.is_some() => {
                // A trigger can insert into the same table. Its update
                // hook gives no depth, so the id would be ambiguous.
                if self.write.targets(database, table_name) {
                    self.write = Write::Rows;
                }
            }
            Insert { table_name } | Delete { table_name } | Update { table_name, .. }
                if context.accessor.is_none() && matches!(self.write, Write::None) =>
            {
                self.write = if matches!(table_name, "sqlite_master" | "sqlite_temp_master") {
                    // DROP TABLE can cascade to rows in other tables.
                    Write::Schema
                } else if matches!(context.action, Insert { .. }) {
                    Write::Insert { database: database.into(), table: table_name.into() }
                } else {
                    Write::Rows
                };
            }
            _ => {}
        }
    }
}

// A schema change can make SQLite prepare the statement again during
// the step. Virtual tables also prepare their own writes then. Keep
// both observations until SQLite tells us if it re-prepared ours.
#[derive(Default)]
struct Observations {
    original: Evidence,
    latest: Evidence,
}

/// The observations, which the connection's callbacks share with it.
#[derive(Clone, Default)]
struct Evident(Arc<Mutex<Observations>>);

impl Evident {
    fn current(&self) -> std::sync::MutexGuard<'_, Observations> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// Match rusqlite's statement cache. Retain the classifications of the
// last CACHE writes, so every write still in that cache has one.
const CACHE: usize = 16;

struct Connection {
    db: reading::Shared,
    /// The number of the run that opened the last read, and its columns.
    read: (i64, Vec<String>),
    /// How many rows its next block may have.
    round: u32,
    /// The error that came after rows of the read that were given first.
    late: Option<rusqlite::Error>,
    evidence: Evident,
    writes: std::collections::VecDeque<(String, Write)>,
    /// The number of the last run, and whether it did what it was asked,
    /// once it ended.
    answer: (i64, Option<bool>),
    /// Whether, after a statement of the last text that did what it was
    /// asked, no transaction was open. A `BEGIN` later in the text does not
    /// clear it.
    ended: std::cell::Cell<bool>,
    runs: Arc<Runs>,
}

impl Connection {
    fn new(mut db: rusqlite::Connection) -> rusqlite::Result<Self> {
        let runs = Arc::new(Runs::default());
        let read = Arc::clone(&runs);
        let stops = move || read.stopped.load(Ordering::Relaxed) && !read.gave_up.load(Ordering::Relaxed);
        db.progress_handler(STEPS, Some(stops))?;
        db.set_prepared_statement_cache_capacity(CACHE);
        let evidence = Evident::default();
        let prepared = evidence.clone();
        let told = Arc::clone(&runs);
        db.authorizer(Some(move |context: AuthContext<'_>| {
            if let AuthAction::Pragma { pragma_name, pragma_value: Some(_) } = context.action
                && pragma_name.eq_ignore_ascii_case("busy_timeout")
            {
                told.timed.store(true, Ordering::Relaxed);
            }
            prepared.current().latest.authorize(context);
            Authorization::Allow
        }))?;
        let executed = evidence.clone();
        db.update_hook(Some(move |action: Action, db: &str, table: &str, id: i64| {
            if action == Action::SQLITE_INSERT {
                let mut current = executed.current();
                current.original.inserted(db, table, id);
                current.latest.inserted(db, table, id);
            }
        }))?;
        let db = reading::Shared::new(db);
        let connection = Self {
            db,
            read: Default::default(),
            round: 1,
            late: None,
            evidence,
            writes: Default::default(),
            answer: (0, None),
            ended: Default::default(),
            runs,
        };
        connection.waits()?;
        Ok(connection)
    }

    /// A PRAGMA replaces the handler even in the middle of a batch. Restore
    /// it before preparing the next statement. rusqlite's busy_handler needs
    /// a mutable borrow, while Batch keeps a shared one for the whole text.
    fn waits(&self) -> rusqlite::Result<()> {
        use rusqlite::ffi;
        unsafe extern "C" fn busy(data: *mut std::ffi::c_void, tries: i32) -> i32 {
            // SAFETY: the pointer and lifetime are those of waits below.
            let runs = unsafe { &*data.cast::<Runs>() };
            i32::from(std::panic::catch_unwind(|| runs.waits(tries as usize)).unwrap_or(false))
        }
        let data = Arc::as_ptr(&self.runs).cast_mut().cast();
        // SAFETY: the connection is idle and used exclusively here. Its
        // callbacks run synchronously. The Arc keeps Runs at its address
        // until after db and all its statements have been dropped.
        let code = unsafe { ffi::sqlite3_busy_handler(self.db.idle().handle(), Some(busy), data) };
        if code != ffi::SQLITE_OK {
            return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None));
        }
        Ok(())
    }

    fn keep_waits(&self) -> rusqlite::Result<()> {
        if self.db.is_open() || !self.runs.timed.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        let db = self.db.idle();
        let set: i64 = db.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
        self.runs.patience.store(set.max(0) as u64, Ordering::Relaxed);
        self.waits()
    }

    /// The next rows of the read that is open. SQLite cannot be left while
    /// it looks for a row, so those of a block wait for its last: the first
    /// has one, and they grow only while the rows come quickly.
    fn next_rows(&mut self) -> rusqlite::Result<Vec<u8>> {
        if let Some(error) = self.late.take() {
            return Err(error);
        }
        let since = Instant::now();
        // An order of the tasks has the same blocks each time.
        let soon = || crate::tasks::deterministic() || since.elapsed() < SOON;
        let (mut rows, mut count) = (Vec::new(), 0);
        let read = self.db.read(|row| {
            put_row(row, self.read.1.len(), &mut rows)?;
            count += 1;
            Ok(count < self.round && rows.len() < BLOCK && soon())
        });
        match read {
            Err(error) if count == 0 => return Err(error),
            Err(error) => self.late = Some(error),
            Ok(()) => {}
        }
        self.round = if soon() { self.round.saturating_mul(4) } else { (count / 2).max(1) };
        let mut out = outcome((0, None), &self.read.1, count, rows);
        out.push(u8::from(self.db.is_open() || self.late.is_some()));
        Ok(out)
    }

    /// Whether it reads the database it was opened for.
    fn reads(&mut self) -> bool {
        self.db.alone().query_row("SELECT count(*) FROM main.sqlite_master", [], |_| Ok(())).is_ok()
    }

    fn batch(&mut self, sql: &str) -> rusqlite::Result<(u64, Option<i64>)> {
        self.db.close();
        let db = self.db.idle();
        let mut batch = rusqlite::Batch::new(db, sql);
        let mut last = (0, None);
        loop {
            *self.evidence.current() = Observations::default();
            let Some(mut statement) = batch.next()? else { return Ok(last) };
            self.runs.go_on()?;
            // Middleware can send several statements in one boundary.
            // A later statement in the same text must run whole again.
            let opening = self.evidence.current().latest.opening && db.is_autocommit();
            if opening {
                self.runs.numbers().opening = true;
            }
            // A row from RETURNING can precede a deferred constraint error.
            // Resetting a cursor on drop would hide that error.
            let mut rows = statement.raw_query();
            while rows.next()?.is_some() {}
            drop(rows);
            if opening {
                self.runs.numbers().opening = false;
            }
            if db.is_autocommit() {
                self.ended.set(true);
            }
            last = self.evidence.current().latest.done(db);
            drop(statement);
            self.keep_waits()?;
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        orders::leaves(&self.runs);
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        // The last connection to a file writes its journal back to it, and
        // waits for the disk, but for nobody.
        if let Database::Open(connection, _) = self
            && let Some(connection) = connection.get_mut().unwrap_or_else(|e| e.into_inner()).take()
        {
            crate::cycles::ends(false, move || closed(Some(connection)));
        }
    }
}

/// Closes it, after which a lock may be free.
fn closed(connection: Option<Connection>) {
    drop(connection);
    if crate::tasks::deterministic() {
        orders::lets_go();
    }
}

/// `open`: the database in the file at `path`, made if it is not there, or
/// one in memory for `:memory:`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sqlite_open(path: *const Str) -> *mut NativeObject {
    let path = text(path);
    let here = orders::opens_here(&path);
    let open = move || {
        let connection = match path.as_str() {
            ":memory:" => rusqlite::Connection::open_in_memory(),
            _ => rusqlite::Connection::open(&path),
        }?;
        connection.execute_batch("PRAGMA foreign_keys = ON")?;
        let db = unsafe { connection.handle() };
        let connection = Connection::new(connection)?;
        if here {
            orders::opened_here(db, &connection.runs);
        }
        Ok(connection)
    };
    let opened: rusqlite::Result<_> = match here {
        true => open(),
        false => crate::io::host(true, open),
    };
    native::new(match opened {
        Ok(connection) => {
            let stop = Stop { runs: connection.runs.clone(), handle: connection.db.interrupter() };
            Database::Open(Mutex::new(Some(connection)), stop)
        }
        Err(error) => Database::Failed(error.to_string()),
    })
}

/// Why the database did not open, or nothing.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sqlite_failure(object: *mut NativeObject, region: *mut crate::regions::Region) -> *mut Str {
    match native::get::<Database>(object) {
        Some(Database::Failed(why)) => crate::strings::str_in(region, why.as_bytes()),
        _ => crate::strings::str_in(region, b""),
    }
}

/// Runs a statement with its parameters, encoded, or, as a `batch`, the
/// statements of a text without parameters, and gives what it did: 0, then
/// the rows it changed, the last row's id, a byte saying if it has one,
/// the column names and the rows, or 1, the error kind, message, code and
/// the constraint it names. `number` tells the run from the others of its
/// connection, for `answer`. A cancellation, a deadline or a `recover`'s
/// alarm interrupts a statement. At a transaction boundary only the
/// wait for a lock while opening can be interrupted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sqlite_run(
    object: *mut NativeObject,
    sql: *const Str,
    parameters: *mut ArrayHeader,
    batch: u8,
    first_only: u8,
    number: i64,
    whole: u8,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let (sql, parameters) = (text(sql), unsafe { array_items::<u8>(parameters) }.to_vec());
    let work = move |connection: &mut Connection| {
        match batch != 0 {
            true => connection.batch(&sql).map(|done| outcome(done, &[], 0, Vec::new())),
            false => single(connection, &sql, &parameters, first_only != 0),
        }
        .map_err(|error| refused(&error, &sql))
    };
    on_host(object, number, whole != 0, region, work)
}

/// `rows`: the first rows of a query, up to `BLOCK` bytes and at least one,
/// as `run` gives them and then a byte that says whether the query is still
/// open at the next, for `more`. Only one that SQLite says that writes
/// nothing stays open; another runs to its end here, so closing it early
/// neither undoes what it wrote nor hides an error of its end.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sqlite_rows(
    object: *mut NativeObject,
    sql: *const Str,
    parameters: *mut ArrayHeader,
    number: i64,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let (sql, parameters) = (text(sql), unsafe { array_items::<u8>(parameters) }.to_vec());
    let work = move |connection: &mut Connection| {
        opened(connection, &sql, &parameters, number).map_err(|error| refused(&error, &sql))
    };
    on_host(object, number, false, region, work)
}

/// `more`: the next rows of the query that run `read` opened, as `rows`
/// gives the first.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sqlite_more(
    object: *mut NativeObject,
    read: i64,
    number: i64,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let work = move |connection: &mut Connection| match (connection.db.is_open() || connection.late.is_some())
        && connection.read.0 == read
    {
        true => connection.next_rows().map_err(|error| refused(&error, "")),
        false => Err(failed(OTHER, "the rows were closed", "", "")),
    };
    on_host(object, number, false, region, work)
}

/// `rest`: closes the query that run `read` opened, if it is still open.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sqlite_rest(object: *mut NativeObject, read: i64) {
    let Some(Database::Open(connection, stop)) = native::get::<Database>(object) else { return };
    if crate::panics::alone_cannot("uses an open database") {
        return;
    }
    let connection = lasting(connection);
    let close = move || {
        if let Some(connection) = connection.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
            && connection.read.0 == read
        {
            connection.db.close();
            connection.late = None;
        }
    };
    match stop.runs.is_here() {
        true => orders::runs(&stop.runs, close),
        false => crate::io::host(true, close),
    }
}

/// The connection for a thread of the host: it outlives the work, which the
/// program waits for.
fn lasting(connection: &Mutex<Option<Connection>>) -> &'static Mutex<Option<Connection>> {
    unsafe { &*(connection as *const _) }
}

/// Runs `work`, whose number is `number`, on a thread of the host or in place,
/// and gives its reply.
fn on_host(
    object: *mut NativeObject,
    number: i64,
    whole: bool,
    region: *mut crate::regions::Region,
    work: impl FnOnce(&mut Connection) -> Result<Vec<u8>, Vec<u8>> + Send + 'static,
) -> *mut ArrayHeader {
    let Some(Database::Open(connection, stop)) = native::get::<Database>(object) else {
        return crate::arrays::byte_array_in(region, &failed(0, "the database is not open", "", ""));
    };
    let nothing = || match crate::panics::unwinds() {
        true => std::ptr::null_mut(),
        false => crate::arrays::byte_array_in(region, &failed(OTHER, "interrupted", "", "")),
    };
    if crate::panics::alone_cannot("uses an open database") || !whole && crate::tasks::refused() {
        return nothing();
    }
    let connection = lasting(connection);
    let run = move |waiter| {
        let mut connection = connection.lock().unwrap_or_else(|e| e.into_inner());
        let Some(connection) = connection.as_mut() else {
            return (Some(failed(CONNECTION, "the database is closed", "", "")), waiter);
        };
        connection.answer = (number, None);
        connection.runs.starts(number, whole, waiter);
        connection.ended.set(false);
        let none_open = connection.db.is_autocommit();
        let done = work(connection);
        let (cut, waiter) = connection.runs.ends();
        // If it fails, SQLite waits by itself.
        _ = connection.keep_waits();
        // A text that was stopped or failed after a BEGIN of its own leaves
        // that transaction to nobody: what others write next on the
        // connection would be lost with it.
        if done.is_err() && none_open && !connection.db.is_autocommit() {
            _ = connection.db.alone().execute_batch("ROLLBACK");
        }
        connection.answer.1 = Some(done.is_ok());
        let value = done.unwrap_or_else(|mut refusal| {
            // Of a file that an ATTACH names: the connection is as it was.
            if refusal[1] == CONNECTION && connection.reads() {
                refusal[1] = OTHER;
            }
            refusal
        });
        ((!cut).then_some(value), waiter)
    };
    let out = if stop.runs.is_here() {
        orders::runs(&stop.runs, || run(None).0)
    } else if crate::tasks::current().is_null() || crate::replay::on() || crate::tasks::cleans_whole() {
        crate::io::host(true, || run(None).0)
    } else if whole || crate::tasks::deterministic() {
        with_pauses(&stop.runs, run)
    } else {
        crate::io::host_stopped(move || run(None).0, || stop.ask(number)).flatten()
    };
    let Some(out) = out else {
        crate::panics::start_noted();
        return nothing();
    };
    crate::arrays::byte_array_in(region, &out)
}

/// As `io::host`, but at each interruptible pause in the busy handler
/// the thread hands back the wait. Only the pause can be cancelled. The
/// task waits for the thread again even then, before any cleanup runs.
fn with_pauses<R: Send + 'static>(
    runs: &Arc<Runs>,
    job: impl FnOnce(Option<Arc<Wait>>) -> (R, Option<Arc<Wait>>) + Send + 'static,
) -> R {
    crate::cycles::none_collecting("a statement of SQLite runs");
    crate::tasks::stop_point();
    let result = Arc::new(Mutex::new(None));
    let mut wait = Wait::new();
    let (slot, first) = (result.clone(), wait.clone());
    crate::tasks::HOST_WORK.fetch_add(1, Ordering::SeqCst);
    let clock = crate::clock::host_begins();
    let _held = crate::tasks::holds_clock(|| true);
    crate::io::submit(
        Box::new(move || {
            let (value, last) = job(Some(first));
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(value);
            Wait::fire(last.expect("the task waits for the statement"), 0);
            crate::clock::host_ended(clock);
            crate::tasks::host_work_ended();
        }),
        true,
    );
    while wait.block_fully() != 0 {
        let until = runs.numbers().until.take().expect("SQLite waits for a lock");
        if crate::tasks::blocks_until(&Wait::new(), until, until, true).is_none() || crate::tasks::stops() {
            runs.gave_up.store(true, Ordering::Relaxed);
        }
        wait = Wait::new();
        runs.numbers().waiter = Some(wait.clone());
        runs.asked.notify_one();
    }
    result.lock().unwrap_or_else(|e| e.into_inner()).take().expect("the statement finished")
}

/// How a run ended, for a task stopped before it saw what the run gave: 0
/// when it did not end, 1 when it did what it was asked, 2 when SQLite
/// refused it, or never had it, as the last run has another number.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sqlite_answer(object: *mut NativeObject, number: i64) -> i64 {
    let Some(Database::Open(connection, _)) = native::get::<Database>(object) else { return 0 };
    match connection.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|connection| connection.answer) {
        Some((run, _)) if run != number => 2,
        Some((_, Some(true))) => 1,
        Some((_, Some(false))) => 2,
        _ => 0,
    }
}

/// What the last run did to the transaction it was in, as `transactions.to`
/// names it: 0, it is open; 1, the run ended it; 2, it ended it and began
/// another; 3, a conflict or a trigger rolled it back.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sqlite_left(object: *mut NativeObject) -> i64 {
    crate::tasks::stalls::here(crate::tasks::stalls::Point::Ended);
    let Some(Database::Open(connection, _)) = native::get::<Database>(object) else { return 0 };
    let connection = connection.lock().unwrap_or_else(|e| e.into_inner());
    let Some(connection) = connection.as_ref() else { return 0 };
    match (connection.db.is_autocommit(), connection.ended.get()) {
        (false, false) => 0,
        (false, true) => 2,
        (true, false) if connection.answer.1 != Some(true) => 3,
        _ => 1,
    }
}

/// Closes the database, however many handles the program keeps: a
/// transaction left open rolls back and lets go of the file's locks.
#[unsafe(no_mangle)]
pub extern "C" fn tondo_rt_sqlite_close(object: *mut NativeObject) {
    let Some(Database::Open(connection, stop)) = native::get::<Database>(object) else { return };
    if crate::panics::alone_cannot("uses an open database") {
        return;
    }
    let connection = lasting(connection);
    let close = move || closed(connection.lock().unwrap_or_else(|e| e.into_inner()).take());
    match stop.runs.is_here() {
        true => close(),
        false => crate::io::host(true, close),
    }
}

/// How many bytes of rows a query that is read by blocks gives at once,
/// past which it stops at the end of a row.
const BLOCK: usize = 16 * 1024;

/// Past how long such a query gives the rows it has, and fewer the next time.
const SOON: Duration = Duration::from_millis(5);

fn opened(connection: &mut Connection, sql: &str, parameters: &[u8], number: i64) -> rusqlite::Result<Vec<u8>> {
    let sql = begun(connection, sql)?;
    let stays = {
        let statement = connection.db.alone().prepare_cached(sql)?;
        statement.readonly() && statement.column_count() > 0
    };
    if !stays {
        let mut out = prepared(connection, sql, parameters, false)?;
        out.push(0);
        return Ok(out);
    }
    let Connection { db, read, round, late, .. } = connection;
    (*round, *late) = (1, None);
    db.open(sql, |statement| {
        *read = (number, names(statement));
        bind(statement, parameters)
    })?;
    connection.next_rows()
}

fn single(connection: &mut Connection, sql: &str, parameters: &[u8], first_only: bool) -> rusqlite::Result<Vec<u8>> {
    let sql = begun(connection, sql)?;
    prepared(connection, sql, parameters, first_only)
}

/// Before a statement is prepared, the only time that SQLite tells what it
/// writes: nothing may stop the run from here until `prepared` keeps it, as
/// the statement stays in the cache.
fn begun<'a>(connection: &mut Connection, sql: &'a str) -> rusqlite::Result<&'a str> {
    connection.runs.go_on()?;
    *connection.evidence.current() = Observations::default();
    Ok(sql.trim())
}

/// Runs a statement of one that `begun` gave, prepared now or since then.
fn prepared(connection: &mut Connection, sql: &str, parameters: &[u8], first_only: bool) -> rusqlite::Result<Vec<u8>> {
    use rusqlite::StatementStatus::RePrepare;
    let db = connection.db.alone();
    let mut statement = db.prepare_cached(sql)?;
    if statement.readonly() {
        return execute(&mut statement, parameters, first_only)
            .map(|(columns, count, rows)| outcome((0, None), &columns, count, rows));
    }
    let entry = connection.writes.iter().position(|(key, _)| key == sql).and_then(|i| connection.writes.remove(i));
    let (key, previous) = entry.unwrap_or_else(|| (sql.to_owned(), Write::None));
    {
        let mut current = connection.evidence.current();
        current.original.write = match std::mem::take(&mut current.latest.write) {
            Write::None => previous,
            fresh => fresh,
        };
    }
    let before = statement.get_status(RePrepare);
    let result = execute(&mut statement, parameters, first_only);
    let observations = std::mem::take(&mut *connection.evidence.current());
    let evidence = if statement.get_status(RePrepare) != before { observations.latest } else { observations.original };
    let done = evidence.done(db);
    if connection.writes.len() == CACHE {
        connection.writes.pop_back();
    }
    connection.writes.push_front((key, evidence.write));
    result.map(|(columns, count, rows)| outcome(done, &columns, count, rows))
}

fn execute(
    statement: &mut rusqlite::Statement<'_>,
    parameters: &[u8],
    first_only: bool,
) -> rusqlite::Result<(Vec<String>, u32, Vec<u8>)> {
    bind(statement, parameters)?;
    let columns = names(statement);
    let mut rows = Vec::new();
    let mut count: u32 = 0;
    if columns.is_empty() {
        statement.raw_execute()?;
    } else {
        let mut cursor = statement.raw_query();
        while let Some(row) = cursor.next()? {
            // Finish stepping even when the caller only wants the first
            // row. A later step can fail or complete a write with RETURNING.
            if first_only && count != 0 {
                continue;
            }
            count += 1;
            put_row(row, columns.len(), &mut rows)?;
        }
    }
    Ok((columns, count, rows))
}

fn names(statement: &rusqlite::Statement<'_>) -> Vec<String> {
    statement.column_names().map(str::to_owned).collect()
}

fn bind(statement: &mut rusqlite::Statement<'_>, parameters: &[u8]) -> rusqlite::Result<()> {
    let mut at = 0;
    let mut index = 1;
    while at < parameters.len() {
        let tag = parameters[at];
        at += 1;
        match tag {
            1 => {
                statement.raw_bind_parameter(index, i64::from_le_bytes(word(parameters, at)))?;
                at += 8;
            }
            2 => {
                statement.raw_bind_parameter(index, f64::from_le_bytes(word(parameters, at)))?;
                at += 8;
            }
            3 | 4 => {
                let length = u32::from_le_bytes(parameters[at..at + 4].try_into().unwrap_or_default()) as usize;
                let value = &parameters[at + 4..at + 4 + length];
                // A text's bytes: `sqlite.to` sends the tag of a text for
                // texts alone, which always hold valid UTF-8.
                if tag == 3 {
                    statement.raw_bind_parameter(index, unsafe { std::str::from_utf8_unchecked(value) })?;
                } else {
                    statement.raw_bind_parameter(index, value)?;
                }
                at += 4 + length;
            }
            _ => statement.raw_bind_parameter(index, rusqlite::types::Null)?,
        }
        index += 1;
    }
    Ok(())
}

fn put_row(row: &rusqlite::Row<'_>, columns: usize, rows: &mut Vec<u8>) -> rusqlite::Result<()> {
    for column in 0..columns {
        match row.get_ref(column)? {
            ValueRef::Null => rows.push(0),
            ValueRef::Integer(value) => {
                rows.push(1);
                rows.extend(value.to_le_bytes());
            }
            ValueRef::Real(value) => {
                rows.push(2);
                rows.extend(value.to_le_bytes());
            }
            ValueRef::Text(value) => put(rows, 3, value),
            ValueRef::Blob(value) => put(rows, 4, value),
        }
    }
    Ok(())
}

fn outcome((affected, last_id): (u64, Option<i64>), columns: &[String], count: u32, rows: Vec<u8>) -> Vec<u8> {
    let mut out = vec![0];
    out.extend(affected.to_le_bytes());
    out.extend(last_id.unwrap_or_default().to_le_bytes());
    out.push(u8::from(last_id.is_some()));
    out.extend((columns.len() as u32).to_le_bytes());
    for name in columns {
        put(&mut out, 3, name.as_bytes());
    }
    out.extend(count.to_le_bytes());
    out.extend(rows);
    out
}

fn word(bytes: &[u8], at: usize) -> [u8; 8] {
    bytes.get(at..at + 8).and_then(|w| w.try_into().ok()).unwrap_or_default()
}

fn put(out: &mut Vec<u8>, tag: u8, value: &[u8]) {
    out.push(tag);
    out.extend((value.len() as u32).to_le_bytes());
    out.extend(value);
}

/// The kinds of `std.sql`'s `ErrorKind`, in order.
const CONNECTION: u8 = 0;
const UNIQUE: u8 = 2;
const FOREIGN_KEY: u8 = 3;
const NOT_NULL: u8 = 4;
const CHECK: u8 = 5;
const CONFLICT: u8 = 6;
const SYNTAX: u8 = 7;
const OTHER: u8 = 10;

fn failed(kind: u8, message: &str, code: &str, constraint: &str) -> Vec<u8> {
    let mut out = vec![1, kind];
    for part in [message, code, constraint] {
        put(&mut out, 3, part.as_bytes());
    }
    out
}

/// An error of SQLite as one of `std.sql`, with the constraint its message
/// names: `UNIQUE constraint failed: users.email`.
fn refused(error: &rusqlite::Error, text: &str) -> Vec<u8> {
    use rusqlite::ffi;
    let (code, message, place) = match (error, error.sqlite_error()) {
        // One that SQLite can place in the text, which rusqlite would quote.
        (rusqlite::Error::SqlInputError { error, msg, sql, offset }, _) => {
            (error, msg.clone(), place(text, sql, *offset))
        }
        (_, Some(code)) => (code, error.to_string(), String::new()),
        _ => return failed(OTHER, &brief(&error.to_string()), "", ""),
    };
    let kind = match code.extended_code {
        ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => UNIQUE,
        ffi::SQLITE_CONSTRAINT_FOREIGNKEY => FOREIGN_KEY,
        ffi::SQLITE_CONSTRAINT_NOTNULL => NOT_NULL,
        ffi::SQLITE_CONSTRAINT_CHECK => CHECK,
        _ if matches!(code.code, ffi::ErrorCode::DatabaseBusy | ffi::ErrorCode::DatabaseLocked) => CONFLICT,
        _ if matches!(code.code, ffi::ErrorCode::CannotOpen | ffi::ErrorCode::NotADatabase) => CONNECTION,
        // Only SQLite's own words, not those a trigger raises.
        _ if code.extended_code & 0xff == ffi::SQLITE_ERROR
            && ["syntax error", "no such", "unrecognized token", "incomplete input"]
                .iter()
                .any(|said| message.contains(said)) =>
        {
            SYNTAX
        }
        _ => OTHER,
    };
    let constraint = match kind {
        UNIQUE | FOREIGN_KEY | NOT_NULL | CHECK => message.rsplit_once(": ").map_or("", |(_, name)| name),
        _ => "",
    };
    failed(kind, &(brief(&message) + &place), &code.extended_code.to_string(), constraint)
}

/// The start of a message's first line, as SQLite's may hold a value whole,
/// or the rest of the text after a string never closed.
fn brief(message: &str) -> String {
    let line = message.lines().next().unwrap_or_default();
    let start: String = line.chars().take(200).collect();
    if start.len() < message.len() { start + "…" } else { start }
}

/// Where in the whole text a statement fails, which runs from its place
/// there to the end: SQLite counts bytes from the statement's start.
fn place(text: &str, statement: &str, offset: i32) -> String {
    let start = [text, text.trim_end()].iter().find_map(|text| text.strip_suffix(statement)).map(str::len);
    let before = start.and_then(|start| text.get(..start + usize::try_from(offset).ok()?));
    before.map_or(String::new(), |before| {
        let line = before.rsplit('\n').next().unwrap_or_default();
        format!(" (line {}, column {})", before.matches('\n').count() + 1, line.chars().count() + 1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::StatementStatus::{RePrepare, Run};

    #[test]
    fn cached_writes_refresh_their_target_when_the_schema_changes() -> rusqlite::Result<()> {
        let mut connection = Connection::new(rusqlite::Connection::open_in_memory()?)?;
        connection.batch("CREATE TABLE t(id INTEGER PRIMARY KEY)")?;
        let sql = "INSERT INTO t VALUES(?1)";
        for (id, ddl, expected) in [
            (1i64, "", Some(1)),
            (2, "", Some(2)),
            (3, "CREATE TRIGGER copy AFTER INSERT ON t WHEN NEW.id=3 BEGIN INSERT INTO t VALUES(30); END", None),
            (4, "", None),
            (5, "DROP TRIGGER copy", Some(5)),
            (6, "CREATE TEMP TABLE t(id INTEGER PRIMARY KEY)", Some(6)),
            (7, "DROP TABLE temp.t", Some(7)),
        ] {
            connection.batch(ddl)?;
            let mut parameter = vec![1];
            parameter.extend(id.to_le_bytes());
            let reply = single(&mut connection, sql, &parameter, false)?;
            assert_eq!(u64::from_le_bytes(word(&reply, 1)), 1);
            assert_eq!((reply[17] != 0).then(|| i64::from_le_bytes(word(&reply, 9))), expected);
            let statement = connection.db.alone().prepare_cached(sql)?;
            assert!(statement.get_status(Run) > 0, "discarded a cached write");
            assert_eq!(statement.reset_status(RePrepare), i32::from(!ddl.is_empty()));
        }
        Ok(())
    }

    /// A call stopped before its run asks for a number SQLite never had,
    /// and must not take the answer of the run before for its own.
    #[test]
    fn an_answer_is_of_its_own_run() {
        unsafe {
            let object = tondo_rt_sqlite_open(crate::strings::str_new(b":memory:"));
            let run = |sql: &str, number| {
                let (sql, none) = (crate::strings::str_new(sql.as_bytes()), crate::arrays::byte_array(&[]));
                tondo_rt_sqlite_run(object, sql, none, 1, 0, number, 0, std::ptr::null_mut());
            };
            run("BEGIN", 1);
            assert_eq!([1, 2].map(|number| tondo_rt_sqlite_answer(object, number)), [1, 2]);
            run("SELEC 1", 2);
            assert_eq!(tondo_rt_sqlite_answer(object, 2), 2);
            native::tondo_rt_native_release(object);
        }
    }

    /// A collection lets a database go and writes none of it: its journal is
    /// back in its file, and gone, once the collection is over.
    #[test]
    fn a_collection_waits_for_no_database() {
        let path = std::env::temp_dir().join(format!("tondo-let-go-{}.db", std::process::id()));
        let journal = path.with_extension("db-wal");
        unsafe {
            let object = tondo_rt_sqlite_open(crate::strings::str_new(path.to_str().unwrap().as_bytes()));
            for (number, sql) in [(1, "PRAGMA journal_mode = WAL"), (2, "CREATE TABLE t(x)")] {
                let (sql, none) = (crate::strings::str_new(sql.as_bytes()), crate::arrays::byte_array(&[]));
                tondo_rt_sqlite_run(object, sql, none, 1, 0, number, 0, std::ptr::null_mut());
            }
            assert!(journal.exists(), "it has no journal to write back");
            crate::cycles::let_go_here(|| {
                native::tondo_rt_native_release(object);
                assert!(journal.exists(), "the collection closed it");
            });
        }
        let since = Instant::now();
        while journal.exists() {
            assert!(since.elapsed() < Duration::from_secs(600), "nobody closed it");
            std::thread::yield_now();
        }
        std::fs::remove_file(path).unwrap();
    }

    /// Hundreds of databases let go in one collection close on the threads
    /// that short work of the host has, and not on one each, which the system
    /// may refuse. Each close waits here until the test looked.
    #[test]
    fn databases_let_go_together_share_the_threads_of_the_host() {
        let path = "sqlite::tests::databases_let_go_together_share_the_threads_of_the_host";
        if !crate::passes_alone(path, None) {
            return;
        }
        /// Goes with its connection, as that closes, once the test looked.
        struct Waits(Arc<Mutex<()>>);
        impl Drop for Waits {
            fn drop(&mut self) {
                drop(self.0.lock().unwrap_or_else(|e| e.into_inner()));
            }
        }
        const DATABASES: usize = 300;
        let looks = Arc::new(Mutex::new(()));
        let databases: Vec<usize> = (0..DATABASES)
            .map(|_| {
                let mut db = rusqlite::Connection::open_in_memory()?;
                let waits = Waits(looks.clone());
                let hook = move || {
                    let _ = &waits;
                    false
                };
                db.commit_hook(Some(hook))?;
                let connection = Connection::new(db)?;
                let stop = Stop { runs: connection.runs.clone(), handle: connection.db.interrupter() };
                Ok(native::new(Database::Open(Mutex::new(Some(connection)), stop)) as usize)
            })
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let held = looks.lock().unwrap();
        crate::cycles::let_go_here(|| {
            databases.iter().for_each(|&object| unsafe { native::tondo_rt_native_release(object as *mut _) });
        });
        // Started or not, a thread is counted before the work is left to it.
        let threads = crate::io::threads();
        drop(held);
        assert!(threads < DATABASES / 2, "{threads} threads close {DATABASES} databases");
        let since = Instant::now();
        while Arc::strong_count(&looks) > 1 {
            assert!(since.elapsed() < Duration::from_secs(600), "not every database closed");
            std::thread::yield_now();
        }
    }

    /// A statement that never ends, and gives no row.
    const ENDLESS: &str = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n) SELECT x FROM n WHERE x < 0";

    fn stoppable() -> rusqlite::Result<(Connection, Stop)> {
        let connection = Connection::new(rusqlite::Connection::open_in_memory()?)?;
        let stop = Stop { runs: connection.runs.clone(), handle: connection.db.interrupter() };
        Ok((connection, stop))
    }

    /// The first row waits for no other, a block grows by at most four from
    /// the one before and is of a bounded size, and an error comes after the
    /// rows that were found before it.
    #[test]
    fn rows_come_in_blocks_that_start_with_one() -> rusqlite::Result<()> {
        let (mut connection, _) = stoppable()?;
        let sql = "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n)
            SELECT CASE x WHEN 5001 THEN json('[') ELSE printf('%0100d', x) END FROM n";
        let (mut most, mut all) = (1, 0);
        let mut reply = opened(&mut connection, sql, &[], 1)?;
        let error = loop {
            let head = outcome((0, None), &connection.read.1, 0, Vec::new()).len();
            let count = u32::from_le_bytes(reply[head - 4..head].try_into().unwrap());
            assert!((1..=most).contains(&count), "{count} rows, of at most {most}");
            assert!(reply.len() - head < BLOCK + 200, "{} bytes", reply.len());
            assert_eq!(reply.last(), Some(&1), "it goes on");
            (most, all) = (count.saturating_mul(4), all + count);
            match connection.next_rows() {
                Ok(next) => reply = next,
                Err(error) => break error.to_string(),
            }
        };
        assert_eq!((all, error.as_str()), (5000, "malformed JSON"));
        assert!(!connection.db.is_open());
        Ok(())
    }

    /// A request finds its run before it starts, while it is on and after
    /// it, and never the next one.
    #[test]
    fn a_request_stops_the_run_it_names() -> rusqlite::Result<()> {
        let (mut connection, stop) = stoppable()?;
        let mut ran = |number: i64, sql: &str| {
            connection.runs.starts(number, false, None);
            let done = single(&mut connection, sql, &[], false);
            connection.runs.ends();
            done.map(drop).map_err(|error| error.sqlite_error_code())
        };
        let interrupted = Err(Some(rusqlite::ErrorCode::OperationInterrupted));
        stop.ask(1);
        assert_eq!(ran(1, ENDLESS), interrupted);
        stop.ask(1);
        assert_eq!(ran(2, "SELECT 1"), Ok(()));
        std::thread::scope(|scope| {
            // It may be asked before the run starts or in it: both end it.
            scope.spawn(|| stop.ask(3));
            assert_eq!(ran(3, ENDLESS), interrupted);
        });
        stop.ask(3);
        assert_eq!(ran(4, "SELECT 1"), Ok(()));
        Ok(())
    }

    /// Observe the busy handler itself with no sleeping. SQLite replaces
    /// the handler at each PRAGMA, even in the middle of a batch.
    #[test]
    fn only_a_lock_before_the_transaction_can_cut_a_boundary() -> rusqlite::Result<()> {
        let path = std::env::temp_dir().join(format!("tondo-opening-{}.db", std::process::id()));
        let holder = rusqlite::Connection::open(&path)?;
        holder.execute_batch("CREATE TABLE t(x); BEGIN IMMEDIATE")?;
        let mut connection = Connection::new(rusqlite::Connection::open(&path)?)?;
        let mut boundary = |number, sql, interruptible| {
            connection.runs.starts(number, true, None);
            let error = connection.batch(sql).unwrap_err();
            connection.runs.ends();
            assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
            assert_eq!(connection.runs.waiting.load(Ordering::Relaxed), interruptible, "{sql}");
        };
        boundary(1, "PRAGMA busy_timeout=0; /* opening */ BEGIN IMMEDIATE", true);
        boundary(2, "BEGIN; INSERT INTO t VALUES (1)", false);
        connection.batch("ROLLBACK; PRAGMA busy_timeout=1234; SELECT 1")?;
        assert_eq!(connection.runs.patience.load(Ordering::Relaxed), 1234);
        drop((connection, holder));
        std::fs::remove_file(path).unwrap();
        Ok(())
    }

    /// A run that waits for a lock is asked to stop there, however long it may
    /// wait, and its transaction goes on.
    #[test]
    fn a_request_ends_a_wait_for_a_lock() -> rusqlite::Result<()> {
        let path = std::env::temp_dir().join(format!("tondo-waits-{}.db", std::process::id()));
        let holder = rusqlite::Connection::open(&path)?;
        holder.execute_batch("CREATE TABLE t(x); BEGIN IMMEDIATE")?;
        let mut connection = Connection::new(rusqlite::Connection::open(&path)?)?;
        let stop = Stop { runs: connection.runs.clone(), handle: connection.db.interrupter() };
        // As the program sets it: for an hour.
        connection.batch("PRAGMA busy_timeout = 3600000")?;
        connection.keep_waits()?;
        connection.batch("CREATE TEMP TABLE mine(x); BEGIN; INSERT INTO mine VALUES(1)")?;
        // The step at which SQLite asks whether to go on falls anywhere in a
        // statement that is kept, also as it gives up.
        for number in 1..400 {
            connection.runs.starts(number, false, None);
            let done = std::thread::scope(|scope| {
                let asks = scope.spawn(|| {
                    // Once it waits, as one that did not begin is interrupted.
                    while !stop.runs.waiting.load(Ordering::Relaxed) {
                        std::thread::yield_now();
                    }
                    stop.ask(number);
                });
                let done = single(&mut connection, "INSERT INTO t VALUES(1)", &[], false);
                asks.join().unwrap();
                done
            });
            connection.runs.ends();
            assert_eq!(done.unwrap_err().sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
            assert!(!connection.db.is_autocommit(), "the transaction was undone, at {number}");
        }
        holder.execute_batch("COMMIT")?;
        connection.batch("INSERT INTO t SELECT x FROM mine; COMMIT")?;
        assert_eq!(holder.query_row("SELECT count(*) FROM t", [], |row| row.get(0)), Ok(1));
        drop((connection, holder));
        std::fs::remove_file(path).unwrap();
        Ok(())
    }

    /// A write stopped before its first step counts its rows when it runs
    /// again.
    #[test]
    fn a_write_that_never_began_counts_when_it_runs() -> rusqlite::Result<()> {
        let (mut connection, stop) = stoppable()?;
        connection.batch("CREATE TABLE t(id INTEGER PRIMARY KEY)")?;
        let mut ran = |number: i64| {
            connection.runs.starts(number, false, None);
            let done = single(&mut connection, "INSERT INTO t VALUES(7)", &[], false);
            connection.runs.ends();
            done
        };
        stop.ask(1);
        assert!(ran(1).is_err());
        assert_eq!(ran(2)?, outcome((1, Some(7)), &[], 0, Vec::new()));
        Ok(())
    }

    /// Between the look that finds a run and the interrupt, which names
    /// none, that run does not end, so the next one cannot start.
    #[test]
    fn no_run_starts_between_a_look_and_its_interrupt() -> rusqlite::Result<()> {
        let (mut connection, stop) = stoppable()?;
        connection.runs.starts(1, false, None);
        let (runs, (tell, told)) = (connection.runs.clone(), std::sync::mpsc::channel());
        std::thread::scope(|scope| {
            stop.ask_with(1, || {
                scope.spawn(move || {
                    runs.ends();
                    runs.starts(2, false, None);
                    tell.send(()).unwrap();
                });
                assert!(stop.runs.numbers.try_lock().is_err(), "the run may end here");
                assert_eq!(told.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
            });
            told.recv().unwrap();
            assert!(single(&mut connection, "SELECT 1", &[], false).is_ok());
        });
        Ok(())
    }
}
