//! SQLite uses one file so history and progress commit together and dashboard
//! queries can span any number of repositories. Import Python's split files once.
use crate::{Result, store::failed};
use sqlx::{
    Connection, SqliteConnection, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Of the tables. Raise it together with `migrate`.
const VERSION: i64 = 5;

fn directory() -> Option<PathBuf> {
    std::env::var_os("MITHRANDIFF_INDEX_DIR")
        .or_else(|| std::env::var_os("MIRA_INDEX_DIR"))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

pub fn path() -> PathBuf {
    directory()
        .unwrap_or_else(|| PathBuf::from("./data/indexes"))
        .join("_app.db")
}

pub async fn open(create: bool) -> Result<SqlitePool> {
    let path = path();
    if create {
        let mut dir = std::fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dir, 0o700);
        dir.create(path.parent().unwrap())
            .map_err(|_| "cannot create SQLite directory. Check MITHRANDIFF_INDEX_DIR")?;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true)
        .create_if_missing(create)
        .with_regexp()
        .busy_timeout(Duration::from_secs(10));
    let options = if create {
        options.journal_mode(SqliteJournalMode::Wal)
    } else {
        options
    };
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .map_err(|_| "cannot open SQLite database. Check MITHRANDIFF_INDEX_DIR")?;
    if !create {
        let version: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .map_err(failed)?;
        if version != VERSION {
            return Err("unsupported SQLite schema. Start the server to update it first");
        }
    }
    Ok(pool)
}

pub async fn migrate(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(failed)?;
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut *tx)
        .await
        .map_err(failed)?;
    match version {
        0 => {
            schema(&mut tx).await.map_err(failed)?;
            let root = directory().unwrap_or_else(|| PathBuf::from("/data/indexes"));
            if root
                .try_exists()
                .map_err(|_| "cannot access SQLite indexes")?
            {
                import(&mut tx, &root).await.map_err(|_| {
                    "cannot import SQLite indexes. Check the index directory and the Python databases"
                })?;
            }
            sqlx::raw_sql(include_str!("../migrations/sqlite/rules.sql"))
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
        }
        1..=VERSION => (),
        _ => {
            return Err(
                "the database was updated by another version of Mithrandiff. Use the newest one",
            );
        }
    }
    if version < 2 {
        for sql in [
            include_str!("../migrations/0006_open_checks.sql"),
            include_str!("../migrations/0007_technologies.sql"),
            "PRAGMA user_version=2",
        ] {
            sqlx::raw_sql(sql).execute(&mut *tx).await.map_err(failed)?;
        }
    }
    if version < 3 {
        for sql in [
            include_str!("../migrations/0008_analyses.sql"),
            "PRAGMA user_version=3",
        ] {
            sqlx::raw_sql(sql).execute(&mut *tx).await.map_err(failed)?;
        }
    }
    if version < 4 {
        for sql in [
            include_str!("../migrations/0009_finding_details.sql"),
            "PRAGMA user_version=4",
        ] {
            sqlx::raw_sql(sql).execute(&mut *tx).await.map_err(failed)?;
        }
    }
    if version < 5 {
        for sql in [
            include_str!("../migrations/0010_closed_findings.sql"),
            "PRAGMA user_version=5",
        ] {
            sqlx::raw_sql(sql).execute(&mut *tx).await.map_err(failed)?;
        }
    }
    tx.commit().await.map_err(failed)
}

// Python added columns over time. Its earliest repository keys had no
// platform, so rebuild those two tables and let the new columns default.
async fn schema(conn: &mut SqliteConnection) -> sqlx::Result<()> {
    use sqlx::AssertSqlSafe;
    let mut rebuild = vec![];
    for table in ["repos", "pr_review_progress"] {
        let old: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info($1)")
            .bind(table)
            .fetch_all(&mut *conn)
            .await?;
        if !old.is_empty() && !old.iter().any(|c| c == "platform") {
            sqlx::query(AssertSqlSafe(format!(
                "ALTER TABLE {table} RENAME TO python_{table}"
            )))
            .execute(&mut *conn)
            .await?;
            rebuild.push(table);
        }
    }
    sqlx::raw_sql(include_str!("../migrations/sqlite/0001_schema.sql"))
        .execute(&mut *conn)
        .await?;
    for table in rebuild {
        let columns: String = sqlx::query_scalar(
            "SELECT group_concat(name) FROM pragma_table_info($1)
             WHERE name IN (SELECT name FROM pragma_table_info('python_' || $1))",
        )
        .bind(table)
        .fetch_one(&mut *conn)
        .await?;
        sqlx::query(AssertSqlSafe(format!(
            "INSERT INTO {table}({columns}) SELECT {columns} FROM python_{table}"
        )))
        .execute(&mut *conn)
        .await?;
    }
    for (table, column, ty) in [
        ("users", "last_login_at", "REAL NOT NULL DEFAULT 0"),
        ("webhook_skips", "installation_id", "INTEGER"),
        ("repos", "last_indexed_at", "REAL"),
        ("repos", "conventions", "TEXT NOT NULL DEFAULT ''"),
        ("repos", "private", "INTEGER"),
        ("repos", "base_branch_policy", "TEXT NOT NULL DEFAULT ''"),
        (
            "pr_review_progress",
            "last_reviewed_sha",
            "TEXT NOT NULL DEFAULT ''",
        ),
        (
            "pr_reviewers",
            "bare_approval",
            "INTEGER NOT NULL DEFAULT 0",
        ),
    ] {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info($1) WHERE name=$2)")
                .bind(table)
                .bind(column)
                .fetch_one(&mut *conn)
                .await?;
        if !exists {
            sqlx::query(AssertSqlSafe(format!(
                "ALTER TABLE {table} ADD COLUMN {column} {ty}"
            )))
            .execute(&mut *conn)
            .await?;
        }
    }
    Ok(())
}

async fn import(dest: &mut SqliteConnection, root: &Path) -> sqlx::Result<()> {
    let mut pending = vec![root.to_owned()];
    let mut files = vec![];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            let path = entry.path();
            if ty.is_dir() {
                pending.push(path);
            } else if ty.is_file()
                && path.extension().is_some_and(|s| s == "db")
                && (path.parent() != Some(root) || path.ends_with("_relationships.db"))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    for file in files {
        let options = SqliteConnectOptions::new().filename(&file).read_only(true);
        let mut source = SqliteConnection::connect_with(&options).await?;
        let mut source = source.begin().await?;
        let relative = file.strip_prefix(root).unwrap();
        if relative == Path::new("_relationships.db") {
            for table in ["relationship_overrides", "custom_edges"] {
                copy(&mut source, dest, table, None, 0).await?;
            }
        } else {
            let name = relative.with_extension("");
            let (owner, repo) = name
                .to_str()
                .and_then(|path| path.rsplit_once('/'))
                .ok_or_else(|| sqlx::Error::Protocol("invalid repository path".into()))?;
            let offset: i64 = sqlx::query_scalar("SELECT coalesce(max(id),0) FROM review_events")
                .fetch_one(&mut *dest)
                .await?;
            for table in [
                "files",
                "symbols",
                "imports",
                "symbol_refs",
                "directories",
                "external_refs",
                "index_runs",
                "review_events",
                "review_comments",
                "pr_replies",
                "pr_fingerprints",
                "review_context",
                "feedback_events",
                "learned_rules",
                "package_manifests",
                "vulnerabilities",
            ] {
                copy(&mut source, dest, table, Some((owner, repo)), offset).await?;
            }
        }
    }
    Ok(())
}

// Stream batches from a read-only connection. ATTACH would limit a transaction
// to ten repositories. Only use identifiers from our own schema.
async fn copy(
    source: &mut SqliteConnection,
    dest: &mut SqliteConnection,
    table: &'static str,
    repo: Option<(&str, &str)>,
    offset: i64,
) -> sqlx::Result<()> {
    use futures_util::TryStreamExt;
    use sqlx::AssertSqlSafe;
    let columns = "SELECT name FROM pragma_table_info($1) ORDER BY cid";
    let old: Vec<String> = sqlx::query_scalar(columns)
        .bind(table)
        .fetch_all(&mut *source)
        .await?;
    if old.is_empty() {
        if matches!(table, "files" | "relationship_overrides" | "custom_edges") {
            return Err(sqlx::Error::Protocol("missing SQLite table".into()));
        }
        return Ok(());
    }
    let current: Vec<String> = sqlx::query_scalar(columns)
        .bind(table)
        .fetch_all(&mut *dest)
        .await?;
    let fields: Vec<_> = current
        .iter()
        .filter(|c| {
            old.contains(c)
                && !matches!(c.as_str(), "owner" | "repo")
                && (c.as_str() != "id" || repo.is_none() || table == "review_events")
        })
        .collect();
    let names = fields
        .iter()
        .map(|name| format!("\"{}\"", name.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(",");
    let read = format!("SELECT json_array({names}) FROM {table} ORDER BY rowid");
    let values = fields
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let value = format!("value ->> {i}");
            // Review ids are local to a file. Move comments with their review.
            match (table, name.as_str()) {
                ("review_events", "id") | ("review_comments", "review_id") => {
                    format!("CASE WHEN ({value})>0 THEN ({value})+$4 ELSE ({value}) END")
                }
                _ => value,
            }
        })
        .collect::<Vec<_>>()
        .join(",");
    let insert = if repo.is_some() {
        format!("INSERT INTO {table}(owner,repo,{names}) SELECT $2,$3,{values} FROM json_each($1)")
    } else {
        format!("INSERT INTO {table}({names}) SELECT {values} FROM json_each($1)")
    };
    let mut rows = sqlx::query_scalar::<_, String>(AssertSqlSafe(read))
        .fetch(source)
        .try_chunks(512);
    while let Some(batch) = rows.try_next().await.map_err(|e| e.1)? {
        let mut query =
            sqlx::query(AssertSqlSafe(insert.clone())).bind(format!("[{}]", batch.join(",")));
        if let Some((owner, name)) = repo {
            query = query.bind(owner).bind(name).bind(offset);
        }
        query.execute(&mut *dest).await?;
    }
    Ok(())
}
