//! The SQLite of `std.sql` (standard library 14.37): the C library, built
//! into the runtime, behind a connection whose statements run on the host's
//! threads, with prepared reads kept. Parameters and rows cross as bytes, a
//! tag and a value each: 0 null, 1 an integer, 2 a float, 3 text, 4 bytes.

use super::native::{self, NativeObject};
use super::{ArrayHeader, Str};
use crate::array_items;
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::hooks::{Action, AuthAction, AuthContext, Authorization};
use rusqlite::types::ValueRef;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn text(s: *const Str) -> String {
    unsafe { crate::str_text(&s) }.to_owned()
}

/// A connection, or why there is none.
enum Database {
    Open(Mutex<Connection>),
    Failed(String),
}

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
        last: Option<i64>,
    },
}

impl Write {
    fn authorize(&mut self, context: AuthContext<'_>) {
        use AuthAction::{Delete, Insert, Update};
        let database = context.database_name.unwrap_or_default();
        match context.action {
            Insert { table_name } if context.accessor.is_some() => {
                // A trigger can insert into the same table. Its update
                // hook gives no depth, so the id would be ambiguous.
                if self.target(database, table_name).is_some() {
                    *self = Self::Rows;
                }
            }
            Insert { table_name } | Delete { table_name } | Update { table_name, .. }
                if context.accessor.is_none() && matches!(self, Self::None) =>
            {
                *self = if matches!(table_name, "sqlite_master" | "sqlite_temp_master") {
                    // DROP TABLE can cascade to rows in other tables.
                    Self::Schema
                } else if matches!(context.action, Insert { .. }) {
                    Self::Insert { database: database.into(), table: table_name.into(), last: None }
                } else {
                    Self::Rows
                };
            }
            _ => {}
        }
    }

    fn target(&mut self, db: &str, name: &str) -> Option<&mut Option<i64>> {
        match self {
            Self::Insert { database, table, last } if database == db && table == name => Some(last),
            _ => None,
        }
    }
}

struct Connection {
    db: rusqlite::Connection,
    write: Arc<Mutex<Write>>,
}

impl Connection {
    fn new(mut db: rusqlite::Connection) -> rusqlite::Result<Self> {
        let write = Arc::new(Mutex::new(Write::None));
        let prepared = Arc::clone(&write);
        db.authorizer(Some(move |context: AuthContext<'_>| {
            prepared.lock().unwrap_or_else(|e| e.into_inner()).authorize(context);
            Authorization::Allow
        }))?;
        let executed = Arc::clone(&write);
        db.update_hook(Some(move |action: Action, db: &str, table: &str, id: i64| {
            if action == Action::SQLITE_INSERT
                && let Some(last) = executed.lock().unwrap_or_else(|e| e.into_inner()).target(db, table)
            {
                *last = Some(id);
            }
        }))?;
        Ok(Self { db, write })
    }

    fn start(&self) {
        *self.write.lock().unwrap_or_else(|e| e.into_inner()) = Write::None;
    }

    fn done(&self) -> (u64, Option<i64>) {
        match *self.write.lock().unwrap_or_else(|e| e.into_inner()) {
            Write::None | Write::Schema => (0, None),
            Write::Rows => (self.db.changes(), None),
            Write::Insert { last, .. } => (self.db.changes(), last),
        }
    }

    fn batch(&self, sql: &str) -> rusqlite::Result<(u64, Option<i64>)> {
        let mut batch = rusqlite::Batch::new(&self.db, sql);
        let mut last = (0, None);
        loop {
            self.start();
            let Some(mut statement) = batch.next()? else { return Ok(last) };
            // Step once as execute_batch does, ignoring any returned rows.
            statement.raw_query().next()?;
            last = self.done();
        }
    }
}

/// `open`: the database in the file at `path`, made if it is not there, or
/// one in memory for `:memory:`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sqlite_open(path: *const Str) -> *mut NativeObject {
    let path = text(path);
    let opened = crate::io::host(true, move || {
        let connection = match path.as_str() {
            ":memory:" => rusqlite::Connection::open_in_memory(),
            _ => rusqlite::Connection::open(&path),
        }?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.execute_batch("PRAGMA foreign_keys = ON")?;
        Connection::new(connection)
    });
    native::new(match opened {
        Ok(connection) => Database::Open(Mutex::new(connection)),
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
/// the constraint it names.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tondo_rt_sqlite_run(
    object: *mut NativeObject,
    sql: *const Str,
    parameters: *mut ArrayHeader,
    batch: u8,
    region: *mut crate::regions::Region,
) -> *mut ArrayHeader {
    let Some(Database::Open(connection)) = native::get::<Database>(object) else {
        return crate::arrays::byte_array_in(region, &failed(0, "the database is not open", "", ""));
    };
    let (sql, parameters) = (text(sql), unsafe { array_items::<u8>(parameters) }.to_vec());
    // The connection outlives the work, which the program waits for.
    let connection: &'static Mutex<Connection> = unsafe { &*(connection as *const _) };
    let out = crate::io::host(true, move || {
        let connection = connection.lock().unwrap_or_else(|e| e.into_inner());
        let done = match batch != 0 {
            true => connection.batch(&sql).map(|done| outcome(done, &[], 0, Vec::new())),
            false => run(&connection, &sql, &parameters),
        };
        done.unwrap_or_else(|error| refused(&error))
    });
    crate::arrays::byte_array_in(region, &out)
}

fn run(connection: &Connection, sql: &str, parameters: &[u8]) -> rusqlite::Result<Vec<u8>> {
    connection.start();
    let mut statement = connection.db.prepare_cached(sql)?;
    let result = execute(connection, &mut statement, parameters);
    // The authorizer only runs at prepare time. Even a failed write
    // must pass it again the next time we see the same SQL.
    if !statement.readonly() {
        statement.discard();
    }
    result
}

fn execute(
    connection: &Connection,
    statement: &mut rusqlite::Statement<'_>,
    parameters: &[u8],
) -> rusqlite::Result<Vec<u8>> {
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
    let columns: Vec<String> = statement.column_names().map(|name| name.to_string()).collect();
    let mut rows = Vec::new();
    let mut count: u32 = 0;
    if columns.is_empty() {
        statement.raw_execute()?;
    } else {
        let mut cursor = statement.raw_query();
        while let Some(row) = cursor.next()? {
            count += 1;
            for column in 0..columns.len() {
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
                    ValueRef::Text(value) => put(&mut rows, 3, value),
                    ValueRef::Blob(value) => put(&mut rows, 4, value),
                }
            }
        }
    }
    Ok(outcome(connection.done(), &columns, count, rows))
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
fn refused(error: &rusqlite::Error) -> Vec<u8> {
    use rusqlite::ffi;
    let message = error.to_string();
    let Some(code) = error.sqlite_error() else { return failed(OTHER, &message, "", "") };
    let kind = match code.extended_code {
        ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => UNIQUE,
        ffi::SQLITE_CONSTRAINT_FOREIGNKEY => FOREIGN_KEY,
        ffi::SQLITE_CONSTRAINT_NOTNULL => NOT_NULL,
        ffi::SQLITE_CONSTRAINT_CHECK => CHECK,
        _ if matches!(code.code, ffi::ErrorCode::DatabaseBusy | ffi::ErrorCode::DatabaseLocked) => CONFLICT,
        _ if matches!(code.code, ffi::ErrorCode::CannotOpen | ffi::ErrorCode::NotADatabase) => CONNECTION,
        _ if message.contains("syntax error") || message.contains("no such") => SYNTAX,
        _ => OTHER,
    };
    let constraint = match kind {
        UNIQUE | FOREIGN_KEY | NOT_NULL | CHECK => message.rsplit_once(": ").map_or("", |(_, name)| name),
        _ => "",
    };
    failed(kind, &message, &code.extended_code.to_string(), constraint)
}
