//! Safe (`#![forbid(unsafe_code)]`) RAII SQLite wrapper over `sqlite` (`sqlite3-src` 3.54.1+).

use std::fmt;
use std::ops::{BitOr, Deref};
use std::path::Path;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OpenFlags {
    read_only: bool,
    read_write: bool,
    create: bool,
    no_mutex: bool,
}

#[allow(dead_code)]
impl OpenFlags {
    pub(crate) const SQLITE_OPEN_READ_ONLY: Self = Self {
        read_only: true,
        read_write: false,
        create: false,
        no_mutex: false,
    };
    pub(crate) const SQLITE_OPEN_READ_WRITE: Self = Self {
        read_only: false,
        read_write: true,
        create: false,
        no_mutex: false,
    };
    pub(crate) const SQLITE_OPEN_CREATE: Self = Self {
        read_only: false,
        read_write: false,
        create: true,
        no_mutex: false,
    };
    pub(crate) const SQLITE_OPEN_NO_MUTEX: Self = Self {
        read_only: false,
        read_write: false,
        create: false,
        no_mutex: true,
    };

    pub(crate) const fn empty() -> Self {
        Self {
            read_only: false,
            read_write: false,
            create: false,
            no_mutex: false,
        }
    }

    fn to_sqlite_flags(self) -> sqlite::OpenFlags {
        let mut flags = sqlite::OpenFlags::new();
        if self.read_only {
            flags = flags.with_read_only();
        }
        if self.read_write {
            flags = flags.with_read_write();
        }
        if self.create {
            flags = flags.with_create();
        }
        if self.no_mutex {
            flags = flags.with_no_mutex();
        }
        flags
    }
}

impl BitOr for OpenFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self {
            read_only: self.read_only || rhs.read_only,
            read_write: self.read_write || rhs.read_write,
            create: self.create || rhs.create,
            no_mutex: self.no_mutex || rhs.no_mutex,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorCode {
    DatabaseBusy,
    DatabaseLocked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SqliteFailureInfo {
    pub(crate) extended_code: i32,
}

#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum Error {
    SqliteFailure(SqliteFailureInfo, Option<String>),
    QueryReturnedNoRows,
    InvalidColumnType(usize, sqlite::Type),
    InvalidColumnIndex(usize),
    Conversion(String),
}

impl Error {
    pub(crate) fn sqlite_error_code(&self) -> Option<ErrorCode> {
        match self {
            Self::SqliteFailure(info, _) => match info.extended_code & 0xff {
                5 => Some(ErrorCode::DatabaseBusy),
                6 => Some(ErrorCode::DatabaseLocked),
                _ => None,
            },
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SqliteFailure(info, Some(msg)) => {
                write!(f, "{msg} (code {})", info.extended_code)
            }
            Self::SqliteFailure(info, None) => {
                write!(f, "sqlite error (code {})", info.extended_code)
            }
            Self::QueryReturnedNoRows => f.write_str("query returned no rows"),
            Self::InvalidColumnType(idx, ty) => {
                write!(f, "invalid column type {ty:?} at index {idx}")
            }
            Self::InvalidColumnIndex(idx) => write!(f, "column index {idx} out of range"),
            Self::Conversion(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for Error {}

impl From<sqlite::Error> for Error {
    fn from(err: sqlite::Error) -> Self {
        let code = err
            .code
            .and_then(|c| i32::try_from(c).ok())
            .unwrap_or_default();
        Self::SqliteFailure(
            SqliteFailureInfo {
                extended_code: code,
            },
            err.message,
        )
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

pub(crate) trait OptionalExtension<T> {
    fn optional(self) -> Result<Option<T>>;
}

impl<T> OptionalExtension<T> for Result<T> {
    fn optional(self) -> Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

pub(crate) trait ToSql {
    fn to_sql(&self) -> sqlite::Value;
}

impl ToSql for i64 {
    fn to_sql(&self) -> sqlite::Value {
        sqlite::Value::Integer(*self)
    }
}

impl ToSql for i32 {
    fn to_sql(&self) -> sqlite::Value {
        sqlite::Value::Integer(i64::from(*self))
    }
}

impl ToSql for f64 {
    fn to_sql(&self) -> sqlite::Value {
        sqlite::Value::Float(*self)
    }
}

impl ToSql for str {
    fn to_sql(&self) -> sqlite::Value {
        sqlite::Value::String(self.to_owned())
    }
}

impl ToSql for String {
    fn to_sql(&self) -> sqlite::Value {
        sqlite::Value::String(self.clone())
    }
}

impl ToSql for [u8] {
    fn to_sql(&self) -> sqlite::Value {
        sqlite::Value::Binary(self.to_vec())
    }
}

impl ToSql for Vec<u8> {
    fn to_sql(&self) -> sqlite::Value {
        sqlite::Value::Binary(self.clone())
    }
}

impl<T: ToSql> ToSql for Option<T> {
    fn to_sql(&self) -> sqlite::Value {
        match self {
            Some(v) => v.to_sql(),
            None => sqlite::Value::Null,
        }
    }
}

impl<T: ToSql + ?Sized> ToSql for &T {
    fn to_sql(&self) -> sqlite::Value {
        (*self).to_sql()
    }
}

pub(crate) trait Params {
    fn bind_into(self, stmt: &mut sqlite::Statement<'_>) -> Result<()>;
}

impl Params for [sqlite::Value; 0] {
    fn bind_into(self, _stmt: &mut sqlite::Statement<'_>) -> Result<()> {
        Ok(())
    }
}

impl Params for &[sqlite::Value] {
    fn bind_into(self, stmt: &mut sqlite::Statement<'_>) -> Result<()> {
        for (idx, val) in self.iter().enumerate() {
            stmt.bind((idx + 1, val))?;
        }
        Ok(())
    }
}

impl Params for Vec<sqlite::Value> {
    fn bind_into(self, stmt: &mut sqlite::Statement<'_>) -> Result<()> {
        for (idx, val) in self.iter().enumerate() {
            stmt.bind((idx + 1, val))?;
        }
        Ok(())
    }
}

pub(crate) fn params_from_iter<I, T>(iter: I) -> Vec<sqlite::Value>
where
    I: IntoIterator<Item = T>,
    T: ToSql,
{
    iter.into_iter().map(|v| v.to_sql()).collect()
}

macro_rules! params {
    () => {
        &[][..] as &[sqlite::Value]
    };
    ($($param:expr),+ $(,)?) => {
        &[$($crate::web_ui::sqlite_compat::ToSql::to_sql(&$param)),+][..]
    };
}
pub(crate) use params;

pub(crate) trait FromSql: Sized {
    fn from_sqlite_value(val: &sqlite::Value, idx: usize) -> Result<Self>;
}

impl FromSql for i64 {
    fn from_sqlite_value(val: &sqlite::Value, idx: usize) -> Result<Self> {
        match val {
            sqlite::Value::Integer(v) => Ok(*v),
            _ => Err(Error::InvalidColumnType(idx, val.kind())),
        }
    }
}

impl FromSql for i32 {
    fn from_sqlite_value(val: &sqlite::Value, idx: usize) -> Result<Self> {
        match val {
            sqlite::Value::Integer(v) => {
                Self::try_from(*v).map_err(|e| Error::Conversion(e.to_string()))
            }
            _ => Err(Error::InvalidColumnType(idx, val.kind())),
        }
    }
}

impl FromSql for String {
    fn from_sqlite_value(val: &sqlite::Value, idx: usize) -> Result<Self> {
        match val {
            sqlite::Value::String(s) => Ok(s.clone()),
            _ => Err(Error::InvalidColumnType(idx, val.kind())),
        }
    }
}

impl FromSql for Vec<u8> {
    fn from_sqlite_value(val: &sqlite::Value, idx: usize) -> Result<Self> {
        match val {
            sqlite::Value::Binary(b) => Ok(b.clone()),
            _ => Err(Error::InvalidColumnType(idx, val.kind())),
        }
    }
}

impl<T: FromSql> FromSql for Option<T> {
    fn from_sqlite_value(val: &sqlite::Value, idx: usize) -> Result<Self> {
        match val {
            sqlite::Value::Null => Ok(None),
            _ => T::from_sqlite_value(val, idx).map(Some),
        }
    }
}

pub(crate) trait RowIndex {
    fn idx(self) -> usize;
}

impl RowIndex for usize {
    fn idx(self) -> usize {
        self
    }
}

pub(crate) struct Row<'a> {
    values: &'a [sqlite::Value],
}

impl Row<'_> {
    pub(crate) fn get<I: RowIndex, T: FromSql>(&self, idx: I) -> Result<T> {
        let i = idx.idx();
        let val = self.values.get(i).ok_or(Error::InvalidColumnIndex(i))?;
        T::from_sqlite_value(val, i)
    }
}

fn read_row(stmt: &sqlite::Statement<'_>) -> Result<Vec<sqlite::Value>> {
    let count = stmt.column_count();
    let mut vals = Vec::with_capacity(count);
    for idx in 0..count {
        vals.push(stmt.read::<sqlite::Value, usize>(idx)?);
    }
    Ok(vals)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransactionBehavior {
    Immediate,
    Deferred,
}

pub(crate) struct Connection {
    inner: sqlite::Connection,
}

impl Connection {
    pub(crate) fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        Ok(Self {
            inner: sqlite::Connection::open(path)?,
        })
    }

    pub(crate) fn open_with_flags<P: AsRef<Path>>(path: P, flags: OpenFlags) -> Result<Self> {
        Ok(Self {
            inner: sqlite::Connection::open_with_flags(path, flags.to_sqlite_flags())?,
        })
    }

    pub(crate) fn busy_timeout(&mut self, timeout: Duration) -> Result<()> {
        let ms = usize::try_from(timeout.as_millis()).unwrap_or(usize::MAX);
        self.inner.set_busy_timeout(ms)?;
        Ok(())
    }

    pub(crate) fn execute_batch(&self, sql: &str) -> Result<()> {
        self.inner.execute(sql)?;
        Ok(())
    }

    pub(crate) fn execute<P: Params>(&self, sql: &str, params: P) -> Result<usize> {
        let mut stmt = self.inner.prepare(sql)?;
        params.bind_into(&mut stmt)?;
        while stmt.next()? == sqlite::State::Row {}
        Ok(self.inner.change_count())
    }

    pub(crate) fn query_row<T, P: Params, F: FnOnce(&Row<'_>) -> Result<T>>(
        &self,
        sql: &str,
        params: P,
        f: F,
    ) -> Result<T> {
        let mut stmt = self.inner.prepare(sql)?;
        params.bind_into(&mut stmt)?;
        match stmt.next()? {
            sqlite::State::Row => {
                let vals = read_row(&stmt)?;
                let row = Row { values: &vals };
                f(&row)
            }
            sqlite::State::Done => Err(Error::QueryReturnedNoRows),
        }
    }

    pub(crate) fn prepare(&self, sql: &str) -> Result<Statement<'_>> {
        Ok(Statement {
            inner: self.inner.prepare(sql)?,
            conn: &self.inner,
        })
    }

    pub(crate) fn last_insert_rowid(&self) -> i64 {
        self.query_row("SELECT last_insert_rowid()", [], |r| r.get(0))
            .unwrap_or(0)
    }

    pub(crate) fn transaction_with_behavior(
        &mut self,
        behavior: TransactionBehavior,
    ) -> Result<Transaction<'_>> {
        let sql = match behavior {
            TransactionBehavior::Immediate => "BEGIN IMMEDIATE",
            TransactionBehavior::Deferred => "BEGIN DEFERRED",
        };
        self.execute_batch(sql)?;
        Ok(Transaction {
            conn: self,
            committed: false,
        })
    }
}

pub(crate) struct Transaction<'conn> {
    conn: &'conn Connection,
    committed: bool,
}

impl Transaction<'_> {
    pub(crate) fn commit(mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT")?;
        self.committed = true;
        Ok(())
    }
}

impl Deref for Transaction<'_> {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        self.conn
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

pub(crate) struct Statement<'conn> {
    inner: sqlite::Statement<'conn>,
    conn: &'conn sqlite::Connection,
}

impl<'conn> Statement<'conn> {
    pub(crate) fn execute<P: Params>(&mut self, params: P) -> Result<usize> {
        self.inner.reset()?;
        params.bind_into(&mut self.inner)?;
        while self.inner.next()? == sqlite::State::Row {}
        Ok(self.conn.change_count())
    }

    pub(crate) fn query_map<T, P: Params, F: FnMut(&Row<'_>) -> Result<T>>(
        &mut self,
        params: P,
        f: F,
    ) -> Result<MappedRows<'_, 'conn, F>> {
        self.inner.reset()?;
        params.bind_into(&mut self.inner)?;
        Ok(MappedRows {
            stmt: &mut self.inner,
            f,
            done: false,
        })
    }
}

pub(crate) struct MappedRows<'stmt, 'conn, F> {
    stmt: &'stmt mut sqlite::Statement<'conn>,
    f: F,
    done: bool,
}

impl<T, F: FnMut(&Row<'_>) -> Result<T>> Iterator for MappedRows<'_, '_, F> {
    type Item = Result<T>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.stmt.next() {
            Ok(sqlite::State::Row) => match read_row(self.stmt) {
                Ok(vals) => {
                    let row = Row { values: &vals };
                    Some((self.f)(&row))
                }
                Err(err) => {
                    self.done = true;
                    Some(Err(err))
                }
            },
            Ok(sqlite::State::Done) => {
                self.done = true;
                None
            }
            Err(err) => {
                self.done = true;
                Some(Err(Error::from(err)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_sqlite_is_patched_for_rustsec_2026_0459() {
        assert!(sqlite::version() >= 3_054_000);
    }

    #[test]
    fn raii_transaction_rolls_back_on_drop_and_statement_reuses_params() {
        let mut conn = Connection::open(":memory:").unwrap();
        conn.execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY, tag BLOB, label TEXT);")
            .unwrap();
        {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            tx.execute(
                "INSERT INTO items (tag, label) VALUES (?1, ?2)",
                params![&[0u8, 255][..], Option::<String>::None],
            )
            .unwrap();
        }
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM items", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );

        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        {
            let mut stmt = tx
                .prepare("INSERT INTO items (tag, label) VALUES (?1, ?2)")
                .unwrap();
            assert_eq!(stmt.execute(params![&b"aa"[..], Some("first")]).unwrap(), 1);
            assert_eq!(
                stmt.execute(params![&b"bb"[..], Option::<&str>::None])
                    .unwrap(),
                1
            );
        }
        let last_id = tx.last_insert_rowid();
        assert_eq!(last_id, 2);
        tx.commit().unwrap();

        let mut q = conn
            .prepare("SELECT tag, label FROM items WHERE id IN (?1, ?2) ORDER BY id ASC")
            .unwrap();
        let rows: Vec<(Vec<u8>, Option<String>)> = q
            .query_map(params_from_iter([1_i64, 2_i64]), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
            .collect::<Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (b"aa".to_vec(), Some("first".to_string())),
                (b"bb".to_vec(), None),
            ]
        );
    }

    #[test]
    fn busy_error_code_maps_extended_and_primary_codes() {
        let busy = Error::from(sqlite::Error {
            code: Some(5),
            message: Some("busy".into()),
        });
        assert_eq!(busy.sqlite_error_code(), Some(ErrorCode::DatabaseBusy));
        let locked_ext = Error::from(sqlite::Error {
            code: Some((1 << 8) | 6),
            message: None,
        });
        assert_eq!(
            locked_ext.sqlite_error_code(),
            Some(ErrorCode::DatabaseLocked)
        );
    }

    #[test]
    fn readonly_flags_allow_select_and_reject_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ro.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE kv (k TEXT PRIMARY KEY); INSERT INTO kv VALUES ('a');")
            .unwrap();
        drop(conn);

        let ro = Connection::open_with_flags(
            &db,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        let val: String = ro
            .query_row("SELECT k FROM kv WHERE k = ?1", params!["a"], |r| r.get(0))
            .unwrap();
        assert_eq!(val, "a");
        assert!(ro.execute("INSERT INTO kv VALUES ('b')", []).is_err());
    }
}
