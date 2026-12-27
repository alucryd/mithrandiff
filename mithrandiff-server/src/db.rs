//! Typed queries shared by both native drivers. In particular we keep PostgreSQL's
//! JSONB, arrays and transaction types, which sqlx::Any cannot represent.
use sqlx::{
    Arguments, Encode, FromRow, PgPool, Postgres, Result, SqlSafeStr, SqlStr, Sqlite, SqlitePool,
    Type,
    postgres::{PgArguments, PgRow},
    sqlite::{SqliteArguments, SqliteRow},
};

pub(crate) enum Pool {
    Pg(PgPool),
    Lite(SqlitePool),
}

pub(crate) enum Transaction {
    Pg(sqlx::Transaction<'static, Postgres>),
    Lite(sqlx::Transaction<'static, Sqlite>),
}

impl Pool {
    pub async fn begin(&self) -> Result<Transaction> {
        match self {
            Self::Pg(pool) => pool.begin().await.map(Transaction::Pg),
            // Take the writer lock before a read/modify/write sequence. SQLite
            // cannot upgrade a read snapshot after another writer commits.
            Self::Lite(pool) => pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .map(Transaction::Lite),
        }
    }
}

impl Transaction {
    pub async fn commit(self) -> Result<()> {
        match self {
            Self::Pg(tx) => tx.commit().await,
            Self::Lite(tx) => tx.commit().await,
        }
    }
}

/// Most statements are shared. Where the syntax differs, build two static
/// strings at compile time. Values always go through bind or array.
pub(crate) enum Sql {
    Shared(SqlStr),
    Pair(&'static str, &'static str),
}

impl From<&'static str> for Sql {
    fn from(sql: &'static str) -> Self {
        Self::Shared(sql.into_sql_str())
    }
}

impl From<sqlx::AssertSqlSafe<String>> for Sql {
    fn from(sql: sqlx::AssertSqlSafe<String>) -> Self {
        Self::Shared(sql.into_sql_str())
    }
}

// Like concat!, with [postgres, sqlite] for alternative expressions, and
// shorthand for common functions and membership in a bound list.
macro_rules! sql {
    (@pg [$pg:expr, $lite:expr]) => {$pg};
    (@lite [$pg:expr, $lite:expr]) => {$lite};
    (@pg object) => {"jsonb_build_object"};
    (@lite object) => {"json_object"};
    (@pg indexed_at) => {r#"to_char(last_indexed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"+00:00"')"#};
    (@lite indexed_at) => {"strftime('%Y-%m-%dT%H:%M:%f000+00:00',nullif(last_indexed_at,0),'unixepoch')"};
    (@pg now) => {"NOW()"};
    (@lite now) => {"unixepoch('subsec')"};
    (@pg [list $n:literal]) => {concat!("=ANY(", $n, ")")};
    (@lite [list $n:literal]) => {concat!(" IN (SELECT value FROM json_each(", $n, "))")};
    (@pg [except $n:literal]) => {concat!("<>ALL(", $n, ")")};
    (@lite [except $n:literal]) => {concat!(" NOT IN (SELECT value FROM json_each(", $n, "))")};
    (@$db:ident $same:expr) => {$same};
    ($($part:tt $(!$args:tt)?),+ $(,)?) => {
        $crate::db::Sql::Pair(
            concat!($(sql!(@pg $part $(!$args)?)),+),
            concat!($(sql!(@lite $part $(!$args)?)),+),
        )
    };
}
pub(crate) use sql;

enum Target<'a> {
    Pool(&'a Pool),
    Transaction(&'a mut Transaction),
}

enum Params {
    Pg(PgArguments),
    Lite(SqliteArguments),
}

pub(crate) struct Statement<'a, Row, Out> {
    target: Target<'a>,
    sql: SqlStr,
    params: Result<Params>,
    map: fn(Row) -> Out,
}

impl<'a> Target<'a> {
    fn statement<R, T>(self, sql: impl Into<Sql>, map: fn(R) -> T) -> Statement<'a, R, T> {
        let params = match &self {
            Self::Pool(Pool::Pg(_)) | Self::Transaction(Transaction::Pg(_)) => {
                Params::Pg(PgArguments::default())
            }
            _ => Params::Lite(SqliteArguments::default()),
        };
        let sql = match (sql.into(), &params) {
            (Sql::Shared(s), _) => s,
            (Sql::Pair(pg, _), Params::Pg(_)) => pg.into_sql_str(),
            (Sql::Pair(_, sqlite), Params::Lite(_)) => sqlite.into_sql_str(),
        };
        Statement {
            target: self,
            sql,
            params: Ok(params),
            map,
        }
    }
}

macro_rules! queries {
    ($target:ident, $($mut:tt)?) => {
        pub fn query(&$($mut)? self, sql: impl Into<Sql>) -> Statement<'_, (), ()> {
            self.query_as(sql)
        }
        pub fn query_as<R>(&$($mut)? self, sql: impl Into<Sql>) -> Statement<'_, R, R> {
            Target::$target(self).statement(sql, std::convert::identity)
        }
        pub fn query_scalar<T>(&$($mut)? self, sql: impl Into<Sql>) -> Statement<'_, (T,), T> {
            Target::$target(self).statement(sql, |(value,)| value)
        }
    };
}
impl Pool {
    queries!(Pool,);
}
impl Transaction {
    queries!(Transaction, mut);
}

macro_rules! run {
    ($self:ident, $query:ident, $method:ident, $finish:ident) => {{
        let sql = $self.sql;
        match ($self.target, $self.params?) {
            (Target::Pool(Pool::Pg(pool)), Params::Pg(args)) => {
                sqlx::$query(sql, args).$method(pool).await?.$finish()
            }
            (Target::Pool(Pool::Lite(pool)), Params::Lite(args)) => {
                sqlx::$query(sql, args).$method(pool).await?.$finish()
            }
            (Target::Transaction(Transaction::Pg(tx)), Params::Pg(args)) => {
                sqlx::$query(sql, args).$method(&mut **tx).await?.$finish()
            }
            (Target::Transaction(Transaction::Lite(tx)), Params::Lite(args)) => {
                sqlx::$query(sql, args).$method(&mut **tx).await?.$finish()
            }
            _ => unreachable!("statement parameters follow their target"),
        }
    }};
}

impl<R, T> Statement<'_, R, T> {
    pub fn sqlite(mut self, sql: impl SqlSafeStr) -> Self {
        if matches!(self.params, Ok(Params::Lite(_))) {
            self.sql = sql.into_sql_str();
        }
        self
    }

    pub fn bind<'v, V>(mut self, value: V) -> Self
    where
        V: Encode<'v, Postgres> + Type<Postgres> + Encode<'v, Sqlite> + Type<Sqlite>,
    {
        if let Ok(params) = &mut self.params {
            let result = match params {
                Params::Pg(args) => args.add(value),
                Params::Lite(args) => args.add(value),
            };
            if let Err(e) = result {
                self.params = Err(sqlx::Error::Encode(e));
            }
        }
        self
    }

    /// PostgreSQL arrays become JSON arrays for SQLite's json_each.
    pub fn array<'v, V>(mut self, value: V) -> Self
    where
        V: Encode<'v, Postgres> + Type<Postgres> + serde::Serialize,
    {
        if let Ok(params) = &mut self.params {
            let result = match params {
                Params::Pg(args) => args.add(value),
                Params::Lite(args) => args.add(sqlx::types::Json(value)),
            };
            if let Err(e) = result {
                self.params = Err(sqlx::Error::Encode(e));
            }
        }
        self
    }
}

impl Statement<'_, (), ()> {
    pub async fn execute(self) -> Result<u64> {
        Ok(run!(self, query_with, execute, rows_affected))
    }
}

impl<R, T> Statement<'_, R, T>
where
    R: Send + Unpin + for<'r> FromRow<'r, PgRow> + for<'r> FromRow<'r, SqliteRow>,
{
    pub async fn fetch_all(self) -> Result<Vec<T>> {
        let rows: Vec<R> = run!(self, query_as_with, fetch_all, into);
        Ok(rows.into_iter().map(self.map).collect())
    }

    pub async fn fetch_optional(self) -> Result<Option<T>> {
        let row: Option<R> = run!(self, query_as_with, fetch_optional, into);
        Ok(row.map(self.map))
    }

    pub async fn fetch_one(self) -> Result<T> {
        self.fetch_optional().await?.ok_or(sqlx::Error::RowNotFound)
    }
}
