//! The database, which can be one that the Python server used before.
use crate::db::sql;
use crate::db::{Pool, Transaction};
use crate::{
    Result,
    command::{Actor, Inline},
    delivery::metadata,
    github::Thread,
    model::Steps,
    progress::Work,
    settings::Dashboard,
};
use mithrandiff_core::{
    confidence::Severity,
    review::{
        Comment,
        learn::{Decided, HumanComment, Judged, Suggestion, patterns},
    },
    scheduler::{Platform, PullRequest},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{
    SqlSafeStr,
    migrate::{MigrateError, Migration, MigrationType, Migrator},
    postgres::PgPoolOptions,
};
use std::{
    collections::BTreeSet,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Tables without a platform column use Python's qualified owner convention.
pub(crate) fn stored_owner(platform: Platform, owner: &str) -> String {
    if platform == Platform::Github {
        owner.into()
    } else {
        format!("_{}/{owner}", platform.as_str())
    }
}

pub(crate) struct Store {
    pub pool: Pool,
    pub platform: Platform,
}

#[derive(Default)]
pub(crate) struct Progress {
    pub reviewed: BTreeSet<String>,
    /// Commit of the last complete review, or empty.
    pub commit: String,
    /// Size-limited or failed files that `review-rest` can retry.
    pub remaining: BTreeSet<String>,
    passes: i32,
}

/// How a pull request was merged.
pub(crate) struct Merge {
    pub url: String,
    pub author: String,
    pub by: String,
}

/// One row of feedback on a merged pull request.
pub(crate) struct Event {
    pub path: String,
    pub line: u64,
    pub category: &'static str,
    pub severity: &'static str,
    /// The body for human reviews, as in Python.
    pub title: String,
    pub signal: &'static str,
    pub actor: String,
}

/// Someone who can sign in to the dashboard.
#[derive(Clone)]
pub(crate) struct User {
    pub id: i32,
    pub name: String,
    pub admin: bool,
    pub theme: String,
    /// The last sign-in, only loaded for the list of users.
    pub seen: f64,
}

type Account = (i32, String, bool, String);

impl From<Account> for User {
    fn from((id, name, admin, theme): Account) -> Self {
        Self {
            id,
            name,
            admin,
            theme,
            seen: 0.0,
        }
    }
}

/// ID, name, access, creation and expiry of an MCP key.
pub(crate) type Key = (String, String, String, f64, Option<f64>);

/// Something a person did, counted once per key.
pub(crate) struct Contribution<'a> {
    pub kind: &'static str,
    pub key: String,
    pub at: f64,
    pub number: u64,
    pub title: &'a str,
    /// Added lines, removed lines and changed files.
    pub size: [u64; 3],
    pub merged: bool,
    pub bot: bool,
}

/// A delivery that may be skipped.
pub(crate) struct Skip {
    pub repo: String,
    pub number: Option<i32>,
    pub event: String,
    pub delivery: String,
    pub installation: Option<i64>,
    pub received: f64,
}

/// Everything to persist about one finished review.
pub(crate) struct Record {
    pub title: String,
    pub url: String,
    pub author: String,
    pub avatar: String,
    pub comments: Vec<Comment>,
    pub key_issues: usize,
    pub total_paths: Vec<String>,
    pub reviewed_paths: Vec<String>,
    pub skipped_paths: Vec<String>,
    pub failed_paths: Vec<String>,
    pub lines_changed: usize,
    pub tokens: u64,
    pub duration: Duration,
    pub outcome: Value,
    /// Findings that were not posted.
    pub dropped: Value,
    /// Set only if every selected file of this commit was reviewed and
    /// delivered. Python diffs its next review against it.
    pub reviewed_sha: Option<String>,
}

// Messages can quote stored values, so log only the SQLSTATE.
pub(crate) fn failed(error: sqlx::Error) -> &'static str {
    match &error {
        sqlx::Error::Database(e) => {
            eprintln!(
                "Mithrandiff database error {}",
                e.code().unwrap_or_default()
            );
            "database query failed"
        }
        sqlx::Error::Configuration(_) => "invalid DATABASE_URL",
        _ => "database unavailable",
    }
}

pub(crate) fn int(n: impl TryInto<i32>) -> i32 {
    n.try_into().unwrap_or(i32::MAX)
}

/// PostgreSQL text cannot hold NUL, which a model may return.
pub(crate) fn text(s: &str) -> String {
    s.replace('\0', "")
}

/// Python writes its IntEnum value into the text column.
fn severity(s: Severity) -> &'static str {
    match s {
        Severity::Blocker => "4",
        Severity::Warning => "3",
        Severity::Suggestion => "2",
        Severity::Nitpick => "1",
    }
}

pub(crate) fn now() -> Result<f64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_secs_f64())
        .map_err(|_| "invalid clock")
}

pub(crate) fn coordinates(pr: &PullRequest) -> Result<(String, &str, i32)> {
    let (owner, repo, number) = raw_coordinates(pr)?;
    Ok((stored_owner(pr.platform, owner), repo, number))
}
pub(crate) fn raw_coordinates(pr: &PullRequest) -> Result<(&str, &str, i32)> {
    let (owner, repo) = pr.repo.split_once('/').ok_or("invalid repository")?;
    let number = i32::try_from(pr.number.get()).map_err(|_| "invalid pull request number")?;
    Ok((owner, repo, number))
}

impl Store {
    /// Only the server creates a database. CLI commands can also run standalone.
    pub async fn configured(url: Option<&str>, server: bool) -> Result<Option<Self>> {
        match url.map(str::trim).filter(|url| !url.is_empty()) {
            Some(url) => Self::open(url).await.map(Some),
            None if server
                || crate::sqlite::path()
                    .try_exists()
                    .map_err(|_| "cannot access SQLite database")? =>
            {
                Ok(Some(Self {
                    platform: Platform::Github,
                    pool: Pool::Lite(crate::sqlite::open(server).await?),
                }))
            }
            None => Ok(None),
        }
    }

    pub async fn open(url: &str) -> Result<Self> {
        if !url.starts_with("postgresql://") && !url.starts_with("postgres://") {
            return Err("DATABASE_URL must be a PostgreSQL URL. Leave it unset for SQLite");
        }
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(10))
            .connect(url)
            .await
            .map_err(failed)?;
        Ok(Self {
            platform: Platform::Github,
            pool: Pool::Pg(pool),
        })
    }

    /// Create or update the tables, whether Python or an older version made them.
    pub async fn migrate(&self) -> Result<()> {
        let pool = match &self.pool {
            Pool::Pg(pool) => pool,
            Pool::Lite(pool) => return crate::sqlite::migrate(pool).await,
        };
        // Released ones must never change, not even a comment. Add another instead.
        let migrations = [
            (
                1,
                "tables of the Python server",
                include_str!("../migrations/0001_python.sql"),
            ),
            (
                2,
                "missing files",
                include_str!("../migrations/0002_missing_files.sql"),
            ),
            (3, "rules", include_str!("../migrations/0003_rules.sql")),
            (
                4,
                "review runs",
                include_str!("../migrations/0004_review_runs.sql"),
            ),
            (
                5,
                "dropped findings",
                include_str!("../migrations/0005_dropped_findings.sql"),
            ),
            (
                6,
                "open checks",
                include_str!("../migrations/0006_open_checks.sql"),
            ),
            (
                7,
                "technologies",
                include_str!("../migrations/0007_technologies.sql"),
            ),
            (
                8,
                "analyses",
                include_str!("../migrations/0008_analyses.sql"),
            ),
            (
                9,
                "finding details",
                include_str!("../migrations/0009_finding_details.sql"),
            ),
        ];
        let migrations = migrations.map(|(version, name, sql)| {
            let sql = sql.into_sql_str();
            Migration::new(version, name.into(), MigrationType::Simple, sql, false)
        });
        let done = Migrator::with_migrations(migrations.into()).run(pool).await;
        done.map_err(|error| match error {
            MigrateError::Execute(e) | MigrateError::ExecuteMigration(e, _) => {
                failed(e);
                "could not create or update the database tables"
            }
            _ => "the database was updated by another version of Mithrandiff. Use the newest one",
        })
    }

    pub async fn has_admin(&self) -> Result<bool> {
        self.pool
            .query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE is_admin)")
            .fetch_one()
            .await
            .map_err(failed)
    }

    pub async fn progress(&self, pr: &PullRequest) -> Result<Option<Progress>> {
        let mut tx = self.pool.begin().await.map_err(failed)?;
        load(&mut tx, pr).await
    }

    /// Whether the last review was of this commit and part of it failed, so that
    /// `review-rest` can retry it.
    pub async fn review_failed(&self, pr: &PullRequest, sha: &str) -> Result<bool> {
        let (owner, repo, number) = coordinates(pr)?;
        let last: Option<String> = self
            .pool
            .query_scalar(
                "SELECT outcome_json FROM review_events WHERE owner=$1 AND repo=$2 \
                 AND pr_number=$3 ORDER BY id DESC LIMIT 1",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .fetch_optional()
            .await
            .map_err(failed)?;
        let outcome: Value = serde_json::from_str(&last.unwrap_or_default()).unwrap_or_default();
        let failures = outcome["diagnostics"]["failures"].as_array();
        let failed = failures.is_some_and(|all| all.iter().any(|f| f["stage"] == "review"));
        Ok(failed && outcome["sha"] == sha)
    }

    /// Keep why a delivery was skipped. A repeated delivery changes nothing.
    pub async fn skipped(&self, skip: &Skip, (filter, reason): (&str, &str)) -> Result<()> {
        let hash = |text: &str| hex::encode(Sha256::digest(text));
        let scope = match skip.installation {
            Some(id) => format!("installation:{id}"),
            None => format!("legacy:{}", skip.repo.to_lowercase()),
        };
        // Python marks what was deleted, which a waiting review must not bring back.
        let insert = self
            .pool
            .query(
                "INSERT INTO webhook_skips (created_at, platform, repository, pr_number, event, \
             filter_name, reason, delivery_hash, installation_id) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9 WHERE $10 > $1 - 86400 \
             AND NOT EXISTS (SELECT 1 FROM webhook_skip_deletions \
             WHERE scope_hash IN ($11,$12) AND deleted_at >= $10) \
             ON CONFLICT (platform, repository, delivery_hash) DO NOTHING",
            )
            .bind(now()?)
            .bind(self.platform.as_str())
            .bind(&skip.repo)
            .bind(skip.number)
            .bind(&skip.event)
            .bind(filter)
            .bind(reason)
            .bind((!skip.delivery.is_empty()).then(|| hash(&skip.delivery)))
            .bind(skip.installation)
            .bind(skip.received)
            .bind(hash(&format!("{}:{}", self.platform.as_str(), skip.repo)))
            .bind(hash(&scope));
        insert.execute().await.map_err(failed)?;
        let prune = self.pool.query(
            "DELETE FROM webhook_skips WHERE id NOT IN \
             (SELECT id FROM webhook_skips ORDER BY created_at DESC, id DESC LIMIT 500)",
        );
        prune.execute().await.map_err(failed)?;
        Ok(())
    }

    /// Settings admins changed in the dashboard.
    pub async fn dashboard(&self, repo: &str) -> Result<Dashboard> {
        let (owner, name) = repo.split_once('/').unwrap_or_default();
        let query = self
            .pool
            .query_as(
                "SELECT (SELECT value FROM settings WHERE key='global_review_overrides'), \
             (SELECT value FROM settings WHERE key='review_model'), \
             (SELECT value FROM settings WHERE key='security_model'), \
             (SELECT value FROM settings WHERE key='review_thinking_mode'), \
             (SELECT value FROM settings WHERE key='security_thinking_mode'), \
             (SELECT value FROM settings WHERE key='critique_thinking_mode'), \
             (SELECT value FROM settings WHERE key='walkthrough_thinking_mode'), \
             (SELECT value FROM settings WHERE key='indexing_thinking_mode'), \
             (SELECT value FROM settings WHERE key='indexing_model'), \
             (SELECT value FROM settings WHERE key='indexing_temperature'), \
             (SELECT base_branch_policy FROM repos WHERE platform=$1 AND owner=$2 AND repo=$3), \
             (SELECT exclude_patterns FROM repos WHERE platform=$1 AND owner=$2 AND repo=$3), \
             (SELECT technologies FROM repos WHERE platform=$1 AND owner=$2 AND repo=$3)",
            )
            .bind(self.platform.as_str())
            .bind(owner)
            .bind(name)
            .fetch_one();
        // Webhooks wait for this and GitHub gives up after 10 seconds.
        let (
            overrides,
            model,
            security,
            thinking,
            guarding,
            critique,
            walkthrough,
            summarizing,
            indexing,
            temperature,
            branches,
            excluded,
            technologies,
        ) = tokio::time::timeout(Duration::from_secs(3), query)
            .await
            .map_err(|_| "database timed out")?
            .map_err(failed)?;
        Ok(Dashboard {
            overrides,
            model,
            security,
            thinking,
            steps: Steps {
                security: guarding,
                critique,
                walkthrough,
                indexing: summarizing,
            },
            indexing,
            temperature,
            branches,
            excluded,
            technologies,
        })
    }

    /// Names of the packages in the repository's index.
    pub async fn packages(&self, pr: &PullRequest) -> Result<Vec<String>> {
        let (owner, repo, _) = coordinates(pr)?;
        let query = self
            .pool
            .query_scalar("SELECT DISTINCT name FROM package_manifests WHERE owner=$1 AND repo=$2")
            .bind(&owner)
            .bind(repo)
            .fetch_all();
        let mut names: Vec<String> = tokio::time::timeout(Duration::from_secs(20), query)
            .await
            .map_err(|_| "database timed out")?
            .map_err(failed)?;
        // Not in SQL, where the order depends on the database's locale.
        names.sort();
        Ok(names)
    }

    /// Every active rule a person wrote, for all repositories and then for this
    /// one, and the ten suggestions with the most samples. Each with the
    /// technologies it is for.
    pub async fn guidance(&self, pr: &PullRequest) -> Result<Vec<(String, String)>> {
        let (owner, repo, _) = coordinates(pr)?;
        let query = self
            .pool
            .query_as(
                "SELECT text, technologies FROM (SELECT *, source='manual' written, row_number() OVER \
             (PARTITION BY source='manual' ORDER BY sample_count DESC, id) place FROM rules \
             WHERE state='active' AND ((owner='' AND repo='') OR (owner=$1 AND repo=$2))) r \
             WHERE written OR place<=10 \
             ORDER BY written DESC, CASE WHEN written THEN owner<>'' END, place",
            )
            .bind(&owner)
            .bind(repo)
            .fetch_all();
        let rules: Vec<(String, String)> = tokio::time::timeout(Duration::from_secs(20), query)
            .await
            .map_err(|_| "database timed out")?
            .map_err(failed)?;
        // Each becomes one item of a list.
        let item = |rule: String| rule.trim().replace('\n', "\n  ");
        let rules = rules.into_iter().map(|(rule, only)| (item(rule), only));
        Ok(rules.collect())
    }

    /// A person's comment on a thread, shown in the dashboard's timeline.
    pub async fn reply(&self, pr: &PullRequest, actor: &Actor, on: &Inline) -> Result<()> {
        let (owner, repo, number) = coordinates(pr)?;
        let id = |n: u64| i64::try_from(n).unwrap_or_default();
        self.pool.query(
            "INSERT INTO pr_replies (owner, repo, pr_number, pr_url, author, author_avatar_url, \
             body, comment_path, comment_line, github_comment_id, in_reply_to_id, created_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
        )
        .bind(&owner)
        .bind(repo)
        .bind(number)
        .bind(&on.url)
        .bind(&actor.login)
        .bind(&actor.avatar_url)
        .bind(text(&on.body))
        .bind(&on.path)
        .bind(int(on.line))
        .bind(id(on.comment))
        .bind(id(on.parent.unwrap_or_default()))
        .bind(now()?)
        .execute()
        .await
        .map(|_| ())
        .map_err(failed)
    }

    /// Python skips this thread at merge time by its path and line, so store
    /// the thread's own location rather than the reply's.
    pub async fn rejected(
        &self,
        pr: &PullRequest,
        url: &str,
        thread: &Thread,
        actor: &str,
    ) -> Result<()> {
        let (owner, repo, number) = coordinates(pr)?;
        let (category, severity, title) = metadata(thread);
        self.pool
            .query(
                "INSERT INTO feedback_events (owner, repo, pr_number, pr_url, comment_path, \
             comment_line, comment_category, comment_severity, comment_title, signal, actor, \
             created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'rejected',$10,$11)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .bind(url)
            .bind(&thread.path)
            .bind(int(thread.line))
            .bind(category)
            .bind(severity)
            .bind(text(&title))
            .bind(actor)
            .bind(now()?)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// The user with this name and their password hash.
    pub async fn credentials(&self, name: &str) -> Result<Option<(User, String)>> {
        let row: Option<(i32, String, bool, String, String)> = self
            .pool
            .query_as(
                "SELECT id, username, is_admin, theme, password_hash FROM users WHERE username=$1",
            )
            .bind(text(name))
            .fetch_optional()
            .await
            .map_err(failed)?;
        Ok(row.map(|(id, name, admin, theme, hash)| ((id, name, admin, theme).into(), hash)))
    }

    pub async fn session(&self, token: &str) -> Result<Option<User>> {
        let row: Option<Account> = self
            .pool
            .query_as(sql!(
                "SELECT u.id, u.username, u.is_admin, u.theme FROM sessions s \
             JOIN users u ON s.user_id=u.id WHERE s.token=$1 AND s.expires_at>",
                now
            ))
            .bind(token)
            .fetch_optional()
            .await
            .map_err(failed)?;
        Ok(row.map(Into::into))
    }

    /// The current owner of an MCP key, and whether it may change anything.
    pub async fn key_owner(&self, hash: &str) -> Result<Option<(User, bool)>> {
        let row: Option<(i32, String, bool, String, String)> = self
            .pool
            .query_as(
                "SELECT u.id, u.username, u.is_admin, u.theme, k.access FROM mcp_api_keys k \
             JOIN users u ON u.id=k.user_id \
             WHERE k.token_hash=$1 AND (k.expires_at IS NULL OR k.expires_at>$2)",
            )
            .bind(hash)
            .bind(now()?)
            .fetch_optional()
            .await
            .map_err(failed)?;
        Ok(row.map(|(id, name, admin, theme, access)| {
            let writes = admin && access == "read-write";
            ((id, name, admin, theme).into(), writes)
        }))
    }

    pub async fn sign_in(&self, user: i32, token: &str, seconds: u32) -> Result<()> {
        let now = now()?;
        if let Pool::Lite(pool) = &self.pool {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(failed)?;
            sqlx::query("UPDATE users SET last_login_at=$1 WHERE id=$2")
                .bind(now)
                .bind(user)
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
            sqlx::query("DELETE FROM sessions WHERE expires_at<=$1")
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
            sqlx::query(
                "INSERT INTO sessions(token,user_id,created_at,expires_at) VALUES ($1,$2,$3,$4)",
            )
            .bind(token)
            .bind(user)
            .bind(now)
            .bind(now + f64::from(seconds))
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
            return tx.commit().await.map_err(failed);
        }
        self.pool
            .query(
                "WITH seen AS (UPDATE users SET last_login_at=$3 WHERE id=$2), \
             expired AS (DELETE FROM sessions WHERE expires_at<=NOW()) \
             INSERT INTO sessions (token, user_id, expires_at) VALUES ($1,$2,to_timestamp($4))",
            )
            .bind(token)
            .bind(user)
            .bind(now)
            .bind(now + f64::from(seconds))
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    pub async fn sign_out(&self, token: &str) -> Result<()> {
        self.pool
            .query("DELETE FROM sessions WHERE token=$1")
            .bind(token)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// End a user's sessions, except the one with this token.
    pub async fn end_sessions(&self, user: i32, keep: Option<&str>) -> Result<()> {
        self.pool
            .query("DELETE FROM sessions WHERE user_id=$1 AND token IS DISTINCT FROM $2")
            .bind(user)
            .bind(keep)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    pub async fn set_password(&self, user: i32, hash: &str) -> Result<()> {
        self.pool
            .query("UPDATE users SET password_hash=$2 WHERE id=$1")
            .bind(user)
            .bind(hash)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    pub async fn set_theme(&self, user: i32, theme: &str) -> Result<()> {
        self.pool
            .query("UPDATE users SET theme=$2 WHERE id=$1")
            .bind(user)
            .bind(theme)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    pub async fn users(&self) -> Result<Vec<User>> {
        let rows: Vec<(i32, String, bool, String, f64)> = self
            .pool
            .query_as("SELECT id, username, is_admin, theme, last_login_at FROM users ORDER BY id")
            .fetch_all()
            .await
            .map_err(failed)?;
        Ok(rows
            .into_iter()
            .map(|(id, name, admin, theme, seen)| User {
                seen,
                ..(id, name, admin, theme).into()
            })
            .collect())
    }

    /// None if the name is taken.
    pub async fn create_user(&self, name: &str, hash: &str, admin: bool) -> Result<Option<User>> {
        let row: Option<Account> = self
            .pool
            .query_as(
                "INSERT INTO users (username, password_hash, is_admin) VALUES ($1,$2,$3) \
             ON CONFLICT (username) DO NOTHING RETURNING id, username, is_admin, theme",
            )
            .bind(text(name))
            .bind(hash)
            .bind(admin)
            .fetch_optional()
            .await
            .map_err(failed)?;
        Ok(row.map(Into::into))
    }

    /// Their sessions and keys go with them.
    pub async fn delete_user(&self, user: i32) -> Result<()> {
        self.pool
            .query("DELETE FROM users WHERE id=$1")
            .bind(user)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    pub async fn keys(&self, user: i32) -> Result<Vec<Key>> {
        self.pool
            .query_as(
                "SELECT id, name, access, created_at, expires_at FROM mcp_api_keys \
             WHERE user_id=$1 ORDER BY created_at DESC",
            )
            .bind(user)
            .fetch_all()
            .await
            .map_err(failed)
    }

    pub async fn create_key(
        &self,
        user: i32,
        id: &str,
        hash: &str,
        name: &str,
        access: &str,
        days: Option<u32>,
    ) -> Result<()> {
        let now = now()?;
        self.pool
            .query(
                "INSERT INTO mcp_api_keys (id, token_hash, user_id, name, access, created_at, \
             expires_at) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            )
            .bind(id)
            .bind(hash)
            .bind(user)
            .bind(text(name))
            .bind(access)
            .bind(now)
            .bind(days.map(|d| now + f64::from(d) * 86400.0))
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Whether the user had this key.
    pub async fn revoke_key(&self, user: i32, id: &str) -> Result<bool> {
        self.pool
            .query("DELETE FROM mcp_api_keys WHERE user_id=$1 AND id=$2")
            .bind(user)
            .bind(text(id))
            .execute()
            .await
            .map(|done| done > 0)
            .map_err(failed)
    }

    pub async fn setting(&self, key: &str) -> Result<Option<String>> {
        self.pool
            .query_scalar("SELECT value FROM settings WHERE key=$1")
            .bind(key)
            .fetch_optional()
            .await
            .map_err(failed)
    }

    pub async fn repo_count(&self) -> Result<i64> {
        self.pool
            .query_scalar("SELECT COUNT(*) FROM repos")
            .fetch_one()
            .await
            .map_err(failed)
    }

    /// Where a pull request stands, from any GitHub event about it.
    pub async fn lifecycle(
        &self,
        pr: &PullRequest,
        details: &Value,
        moment: impl Fn(&Value) -> Option<f64>,
        now: f64,
    ) -> Result<()> {
        let (owner, repo, number) = coordinates(pr)?;
        let string = |value: &Value| text(value.as_str().unwrap_or_default());
        let state = if details["merged"] == true {
            "merged"
        } else if details["state"] == "closed" {
            "closed"
        } else {
            "open"
        };
        self.pool
            .query(
                "INSERT INTO pull_requests (owner, repo, number, author, title, url, state, draft, \
             created_at, updated_at, merged_at, closed_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) \
             ON CONFLICT (owner, repo, number) DO UPDATE SET \
             author=COALESCE(NULLIF(excluded.author,''), pull_requests.author), \
             title=COALESCE(NULLIF(excluded.title,''), pull_requests.title), \
             url=COALESCE(NULLIF(excluded.url,''), pull_requests.url), \
             state=excluded.state, draft=excluded.draft, updated_at=excluded.updated_at, \
             created_at=COALESCE(NULLIF(pull_requests.created_at,0), excluded.created_at), \
             merged_at=COALESCE(NULLIF(excluded.merged_at,0), pull_requests.merged_at), \
             closed_at=COALESCE(NULLIF(excluded.closed_at,0), pull_requests.closed_at)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .bind(string(&details["user"]["login"]))
            .bind(string(&details["title"]))
            .bind(string(&details["html_url"]))
            .bind(state)
            .bind(i32::from(details["draft"] == true))
            .bind(moment(&details["created_at"]).unwrap_or(now))
            .bind(moment(&details["updated_at"]).unwrap_or(now))
            .bind(moment(&details["merged_at"]).unwrap_or_default())
            .bind(moment(&details["closed_at"]).unwrap_or_default())
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Someone was asked for a review. The first time counts, but an estimate
    /// never replaces a known time.
    pub async fn requested(
        &self,
        pr: &PullRequest,
        reviewer: &str,
        at: f64,
        estimate: bool,
    ) -> Result<()> {
        let (owner, repo, number) = coordinates(pr)?;
        self.pool
            .query(
                "INSERT INTO pr_reviewers (owner, repo, pr_number, reviewer, requested_at) \
             VALUES ($1,$2,$3,$4,$5) \
             ON CONFLICT (owner, repo, pr_number, reviewer) DO UPDATE SET \
             requested_at=excluded.requested_at WHERE pr_reviewers.requested_at=0 \
             OR (NOT $6 AND excluded.requested_at<pr_reviewers.requested_at)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .bind(reviewer)
            .bind(at)
            .bind(estimate)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Forget a request nobody answered.
    pub async fn unrequested(&self, pr: &PullRequest, reviewer: &str) -> Result<()> {
        let (owner, repo, number) = coordinates(pr)?;
        self.pool
            .query(
                "DELETE FROM pr_reviewers WHERE owner=$1 AND repo=$2 AND pr_number=$3 \
             AND reviewer=$4 AND responded_at=0",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .bind(reviewer)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// A person's review: the first answer and the latest state.
    pub async fn reviewed(
        &self,
        pr: &PullRequest,
        reviewer: &str,
        at: f64,
        state: &str,
        bare: bool,
    ) -> Result<()> {
        let (owner, repo, number) = coordinates(pr)?;
        let mut tx = self.pool.begin().await.map_err(failed)?;
        tx.query(
            sql!("INSERT INTO pr_reviewers (owner, repo, pr_number, reviewer, responded_at, state, \
             bare_approval) VALUES ($1,$2,$3,$4,$5,$6,$7) \
             ON CONFLICT (owner, repo, pr_number, reviewer) DO UPDATE SET responded_at= \
             ", ["LEAST","min"], "(COALESCE(NULLIF(pr_reviewers.responded_at,0), excluded.responded_at), excluded.responded_at), \
             state=COALESCE(NULLIF(excluded.state,''), pr_reviewers.state), \
             bare_approval=excluded.bare_approval"),
        )
        .bind(&owner)
        .bind(repo)
        .bind(number)
        .bind(reviewer)
        .bind(at)
        .bind(state)
        .bind(i32::from(bare))
        .execute()
        .await
        .map_err(failed)?;
        tx.query(
            "UPDATE pull_requests SET first_review_at=$4 WHERE owner=$1 AND repo=$2 \
             AND number=$3 AND (first_review_at=0 OR first_review_at>$4)",
        )
        .bind(&owner)
        .bind(repo)
        .bind(number)
        .bind(at)
        .execute()
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)
    }

    /// Count something once, for the person and for the day it happened.
    pub async fn contribution(
        &self,
        repo: &str,
        user: &Value,
        done: &Contribution<'_>,
    ) -> Result<()> {
        let login = user["login"].as_str().unwrap_or_default();
        if login.is_empty() {
            return Ok(());
        }
        let (owner, repo) = repo.split_once('/').ok_or("invalid repository")?;
        let owner = stored_owner(self.platform, owner);
        #[allow(clippy::cast_possible_truncation)]
        let day = time::OffsetDateTime::from_unix_timestamp(done.at as i64)
            .map_err(|_| "invalid date")?
            .date()
            .to_string();
        let now = now()?;
        let [additions, deletions, files] = done.size.map(int);
        let mut tx = self.pool.begin().await.map_err(failed)?;
        // Some events lack the ID and avatar. Keep the ones we have.
        let person: i32 = tx.query_scalar(
            "INSERT INTO contributors (provider, external_login, external_id, avatar_url, is_bot, \
             created_at, updated_at) VALUES ($1,$2,$3,$4,$5,$6,$6) \
             ON CONFLICT (provider, external_login) DO UPDATE SET \
             external_id=COALESCE(NULLIF(excluded.external_id,0), contributors.external_id), \
             avatar_url=COALESCE(NULLIF(excluded.avatar_url,''), contributors.avatar_url), \
             is_bot=excluded.is_bot, updated_at=excluded.updated_at RETURNING id",
        )
        .bind(self.platform.as_str())
        .bind(login)
        .bind(user["id"].as_i64().unwrap_or_default())
        .bind(user["avatar_url"].as_str().unwrap_or_default())
        .bind(done.bot)
        .bind(now)
        .fetch_one()
        .await
        .map_err(failed)?;
        let new = tx
            .query(
                "INSERT INTO contributions (contributor_id, owner, repo, kind, external_key, \
             pr_number, title, additions, deletions, changed_files, merged, event_at, event_day, \
             created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) \
             ON CONFLICT (owner, repo, kind, external_key) DO NOTHING",
            )
            .bind(person)
            .bind(&owner)
            .bind(repo)
            .bind(done.kind)
            .bind(&done.key)
            .bind(int(done.number))
            .bind(text(done.title))
            .bind(additions)
            .bind(deletions)
            .bind(files)
            .bind(done.merged)
            .bind(done.at)
            .bind(&day)
            .bind(now)
            .execute()
            .await
            .map_err(failed)?
            == 1;
        if new {
            let of = |kind| i32::from(done.kind == kind);
            tx.query(
                "INSERT INTO contribution_days (contributor_id, day, commits, prs_opened, \
                 prs_merged, reviews, total) VALUES ($1,$2,$3,$4,$5,$6,1) \
                 ON CONFLICT (contributor_id, day) DO UPDATE SET \
                 commits=contribution_days.commits+excluded.commits, \
                 prs_opened=contribution_days.prs_opened+excluded.prs_opened, \
                 prs_merged=contribution_days.prs_merged+excluded.prs_merged, \
                 reviews=contribution_days.reviews+excluded.reviews, \
                 total=contribution_days.total+1",
            )
            .bind(person)
            .bind(&day)
            .bind(of("commit"))
            .bind(of("pr_opened"))
            .bind(of("pr_merged"))
            .bind(of("review"))
            .execute()
            .await
            .map_err(failed)?;
        } else {
            // A push can change the title and size.
            tx.query(
                "UPDATE contributions SET title=$5, additions=$6, deletions=$7, changed_files=$8, \
                 merged=$9 WHERE owner=$1 AND repo=$2 AND kind=$3 AND external_key=$4",
            )
            .bind(&owner)
            .bind(repo)
            .bind(done.kind)
            .bind(&done.key)
            .bind(text(done.title))
            .bind(additions)
            .bind(deletions)
            .bind(files)
            .bind(done.merged)
            .execute()
            .await
            .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }

    /// Record a merge once, then update the counted rules. Returns whether it
    /// was new.
    pub async fn merged(
        &self,
        pr: &PullRequest,
        merge: &Merge,
        findings: Vec<Event>,
        human: Vec<Event>,
    ) -> Result<bool> {
        let (owner, repo, number) = coordinates(pr)?;
        let mut tx = self.rules(pr).await?;
        let known: Vec<(String, String, i32, String)> = tx
            .query_as(
                "SELECT signal, comment_path, comment_line, comment_title FROM feedback_events \
             WHERE owner=$1 AND repo=$2 AND pr_number=$3",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .fetch_all()
            .await
            .map_err(failed)?;
        if known
            .iter()
            .any(|(signal, ..)| signal == "accepted" || signal == "human_review")
        {
            return Ok(false);
        }
        // Later pushes can move a rejected finding, so also match its title.
        let rejected = |e: &Event| {
            known.iter().any(|(signal, path, line, title)| {
                signal == "rejected"
                    && *path == e.path
                    && (*line == int(e.line) || (!title.is_empty() && *title == text(&e.title)))
            })
        };
        let now = now()?;
        for event in findings.iter().filter(|e| !rejected(e)).chain(&human) {
            tx.query(
                "INSERT INTO feedback_events (owner, repo, pr_number, pr_url, comment_path, \
                 comment_line, comment_category, comment_severity, comment_title, signal, actor, \
                 pr_author, created_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .bind(&merge.url)
            .bind(&event.path)
            .bind(int(event.line))
            .bind(event.category)
            .bind(event.severity)
            .bind(text(&event.title))
            .bind(event.signal)
            .bind(&event.actor)
            .bind(&merge.author)
            .bind(now)
            .execute()
            .await
            .map_err(failed)?;
        }
        count_patterns(&mut tx, &owner, repo).await?;
        tx.commit().await.map_err(failed)?;
        Ok(true)
    }

    /// Update the rules that follow from counting feedback.
    pub async fn suggest_patterns(&self, pr: &PullRequest) -> Result<()> {
        let (owner, repo, _) = coordinates(pr)?;
        let mut tx = self.rules(pr).await?;
        count_patterns(&mut tx, &owner, repo).await?;
        tx.commit().await.map_err(failed)
    }

    /// Recent human comments, newest first, and the rules admins decided on. Deleted
    /// ones count as rejected, or the model would suggest them again in other words.
    pub async fn human_reviews(
        &self,
        pr: &PullRequest,
        authors: bool,
    ) -> Result<(Vec<HumanComment>, Vec<Decided>)> {
        let (owner, repo, _) = coordinates(pr)?;
        let comments: Vec<(String, i32, String, String)> = self
            .pool
            .query_as(
                "SELECT comment_path, comment_line, actor, comment_title FROM \
             (SELECT * FROM feedback_events WHERE owner=$1 AND repo=$2 \
             ORDER BY created_at DESC LIMIT 500) recent \
             WHERE signal='human_review' ORDER BY created_at DESC, id",
            )
            .bind(&owner)
            .bind(repo)
            .fetch_all()
            .await
            .map_err(failed)?;
        let decided: Vec<(String, String)> = self.pool.query_as(
            "SELECT CASE state WHEN 'active' THEN 'approved' ELSE 'rejected' END, text FROM rules \
             WHERE ((owner='' AND repo='') OR (owner=$1 AND repo=$2)) AND state<>'suggested' \
             ORDER BY updated_at DESC, id",
        )
        .bind(&owner)
        .bind(repo)
        .fetch_all()
        .await
        .map_err(failed)?;
        let comments = comments
            .into_iter()
            .map(|(path, line, author, body)| HumanComment {
                path,
                line,
                author: authors.then_some(author),
                body,
            })
            .collect();
        let decided = decided
            .into_iter()
            .map(|(status, rule_text)| Decided { status, rule_text })
            .collect();
        Ok((comments, decided))
    }

    /// Replace the undecided rules drawn from human reviews.
    pub async fn suggest(&self, pr: &PullRequest, mut rules: Vec<Suggestion>) -> Result<()> {
        let (owner, repo, _) = coordinates(pr)?;
        let mut tx = self.rules(pr).await?;
        let decided: Vec<String> = tx
            .query_scalar(
                "SELECT path_pattern FROM rules WHERE owner=$1 AND repo=$2 \
             AND source='human_pattern' AND state<>'suggested'",
            )
            .bind(&owner)
            .bind(repo)
            .fetch_all()
            .await
            .map_err(failed)?;
        rules.retain(|rule| !decided.contains(&rule.pattern));
        if rules.is_empty() {
            return Ok(());
        }
        for rule in &rules {
            upsert(&mut tx, &owner, repo, rule).await?;
        }
        let patterns: Vec<_> = rules.into_iter().map(|rule| rule.pattern).collect();
        tx.query(
            sql!("DELETE FROM rules WHERE owner=$1 AND repo=$2 AND state='suggested' \
             AND source='human_pattern' AND path_pattern", [except "$3"]),
        )
        .bind(&owner)
        .bind(repo)
        .array(patterns)
        .execute()
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)
    }

    /// The tables have no unique keys, so take turns changing a repository's rules.
    async fn rules(&self, pr: &PullRequest) -> Result<Transaction> {
        let mut tx = self.pool.begin().await.map_err(failed)?;
        if matches!(tx, Transaction::Lite(_)) {
            return Ok(tx);
        }
        // Fail rather than wait forever behind a stuck session.
        for query in [
            "SET LOCAL lock_timeout='10s'",
            "SET LOCAL statement_timeout='20s'",
        ] {
            tx.query(query).execute().await.map_err(failed)?;
        }
        tx.query("SELECT pg_advisory_xact_lock(hashtextextended('mithrandiff-rules:' || $1, 0))")
            .bind(&pr.repo)
            .execute()
            .await
            .map_err(failed)?;
        Ok(tx)
    }

    /// Paths and titles of the findings people dismissed.
    pub async fn dismissed(&self, pr: &PullRequest) -> Result<Vec<(String, String)>> {
        let (owner, repo, number) = coordinates(pr)?;
        let query = self.pool.query_as(
            "SELECT comment_path, comment_title FROM feedback_events \
             WHERE owner=$1 AND repo=$2 AND pr_number=$3 AND signal='rejected'",
        );
        let rows = query.bind(&owner).bind(repo).bind(number);
        rows.fetch_all().await.map_err(failed)
    }

    /// Remember a check until it is finished, in case the server is killed.
    pub async fn check_opened(
        &self,
        pr: &PullRequest,
        installation: Option<u64>,
        (id, sha): (u64, &str),
    ) -> Result<()> {
        let (_, _, number) = raw_coordinates(pr)?;
        let query = self
            .pool
            .query(
                "INSERT INTO open_checks (platform, repository, pr_number, sha, check_id, \
             installation_id) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING",
            )
            .bind(pr.platform.as_str())
            .bind(&pr.repo)
            .bind(number)
            .bind(sha)
            .bind(i64::try_from(id).map_err(|_| "invalid check ID")?)
            .bind(installation.and_then(|id| i64::try_from(id).ok()));
        query.execute().await.map(|_| ()).map_err(failed)
    }

    pub async fn check_closed(&self, pr: &PullRequest, (id, sha): (u64, &str)) -> Result<()> {
        let query = self
            .pool
            .query(
                "DELETE FROM open_checks \
             WHERE platform=$1 AND repository=$2 AND sha=$3 AND check_id=$4",
            )
            .bind(pr.platform.as_str())
            .bind(&pr.repo)
            .bind(sha)
            .bind(i64::try_from(id).map_err(|_| "invalid check ID")?);
        query.execute().await.map(|_| ()).map_err(failed)
    }

    /// Each check not known to be finished, with its installation, ID and commit.
    pub async fn open_checks(&self) -> Result<Vec<(PullRequest, Option<u64>, (u64, String))>> {
        let rows: Vec<(String, i32, Option<i64>, i64, String)> = self
            .pool
            .query_as(
                "SELECT repository, pr_number, installation_id, check_id, sha \
             FROM open_checks WHERE platform=$1",
            )
            .bind(self.platform.as_str())
            .fetch_all()
            .await
            .map_err(failed)?;
        let checks = rows
            .into_iter()
            .filter_map(|(repo, number, installation, id, sha)| {
                let pr = PullRequest {
                    platform: self.platform,
                    repo,
                    number: u64::try_from(number).ok()?.try_into().ok()?,
                };
                let installation = installation.and_then(|id| id.try_into().ok());
                Some((pr, installation, (id.try_into().ok()?, sha)))
            });
        Ok(checks.collect())
    }

    /// Keep how a review went, with a reason if it failed.
    pub async fn save_run(
        &self,
        pr: &PullRequest,
        work: &Work,
        status: &str,
        error: &str,
    ) -> Result<()> {
        let (owner, repo, number) = coordinates(pr)?;
        let query = self
            .pool
            .query(
                "INSERT INTO review_runs (owner, repo, pr_number, review_id, status, error, steps, \
             duration_ms, created_at, dropped) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .bind(work.review.get())
            .bind(status)
            .bind(text(error))
            .bind(json!(work.usage.steps(true)))
            .bind(int(work.begun.elapsed().as_millis()))
            .bind(now()?)
            .bind(work.dropped.get().unwrap_or(&json!([])))
            .execute();
        let saved = tokio::time::timeout(Duration::from_secs(20), query);
        let saved = saved.await.map_err(|_| "database write timed out")?;
        saved.map(|_| ()).map_err(failed)
    }

    /// Commit the event, its comments and the progress together or not at all.
    /// Returns the ID of the event.
    pub async fn record(&self, pr: &PullRequest, review: &Record) -> Result<i32> {
        tokio::time::timeout(Duration::from_secs(20), self.write(pr, review))
            .await
            .map_err(|_| "database write timed out")?
    }

    async fn write(&self, pr: &PullRequest, review: &Record) -> Result<i32> {
        let (owner, repo, number) = coordinates(pr)?;
        let now = now()?;
        let count = |wanted: &[Severity]| {
            int(review
                .comments
                .iter()
                .filter(|c| wanted.contains(&c.severity))
                .count())
        };
        let categories: BTreeSet<&str> = review
            .comments
            .iter()
            .map(|c| c.category.as_str())
            .filter(|c| !c.is_empty())
            .collect();
        let categories = categories.into_iter().collect::<Vec<_>>().join(",");
        let mut tx = self.pool.begin().await.map_err(failed)?;
        let id: i32 = tx
            .query_scalar(
                "INSERT INTO review_events (owner, repo, pr_number, pr_title, pr_url, \
             comments_posted, blockers, warnings, suggestions, files_reviewed, lines_changed, \
             tokens_used, duration_ms, categories, author, author_avatar_url, reviewed_paths, \
             created_at, outcome_json) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19) \
             RETURNING id",
            )
            .bind(&owner)
            .bind(repo)
            .bind(number)
            .bind(&review.title)
            .bind(&review.url)
            .bind(int(review.comments.len()))
            .bind(count(&[Severity::Blocker]))
            .bind(count(&[Severity::Warning]))
            .bind(count(&[Severity::Suggestion, Severity::Nitpick]))
            .bind(int(review.reviewed_paths.len()))
            .bind(int(review.lines_changed))
            .bind(int(review.tokens))
            .bind(int(review.duration.as_millis()))
            .bind(text(&categories))
            .bind(&review.author)
            .bind(&review.avatar)
            .bind(json!(review.reviewed_paths).to_string())
            .bind(now)
            .bind(review.outcome.to_string())
            .fetch_one()
            .await
            .map_err(failed)?;
        for c in &review.comments {
            let details = json!({"confidence":c.confidence,"found_by":c.found_by,
                "second_look":c.second_look,"self_check":text(&c.self_check)});
            // GitHub's batch endpoint returns no comment IDs. Zero means unknown.
            tx.query(
                "INSERT INTO review_comments (owner, repo, review_id, pr_number, pr_url, path, \
                 line, severity, category, title, body, github_comment_id, created_at, details) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,0,$12,$13)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(id)
            .bind(number)
            .bind(&review.url)
            .bind(text(&c.path))
            .bind(int(c.line))
            .bind(severity(c.severity))
            .bind(text(&c.category))
            .bind(text(&c.title))
            .bind(text(&c.body))
            .bind(now)
            .bind(&details)
            .execute()
            .await
            .map_err(failed)?;
        }
        let mut progress = load(&mut tx, pr).await?.unwrap_or_default();
        progress.merge(review);
        tx.query(sql!(
            "INSERT INTO pr_review_progress (platform, owner, repo, pr_number, total_paths, \
             reviewed_paths, skipped_paths, chunk_index, last_reviewed_sha, updated_at) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,COALESCE($9,''),",
            now,
            ") \
             ON CONFLICT (platform, owner, repo, pr_number) DO UPDATE SET \
             total_paths=EXCLUDED.total_paths, reviewed_paths=EXCLUDED.reviewed_paths, \
             skipped_paths=EXCLUDED.skipped_paths, chunk_index=EXCLUDED.chunk_index, \
             last_reviewed_sha=COALESCE($9, pr_review_progress.last_reviewed_sha), \
             updated_at=",
            now
        ))
        .bind(pr.platform.as_str())
        .bind(raw_coordinates(pr)?.0)
        .bind(repo)
        .bind(number)
        .bind(json!(review.total_paths).to_string())
        .bind(json!(progress.reviewed).to_string())
        .bind(json!(progress.remaining).to_string())
        .bind(progress.passes)
        .bind(&review.reviewed_sha)
        .execute()
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(id)
    }
}

async fn count_patterns(tx: &mut Transaction, owner: &str, repo: &str) -> Result<()> {
    let events: Vec<(String, String, bool)> = tx
        .query_as(
            "SELECT comment_category, comment_path, signal='rejected' FROM \
         (SELECT * FROM feedback_events WHERE owner=$1 AND repo=$2 \
         AND signal IN ('rejected','accepted') AND comment_category NOT IN ('','unknown') \
         ORDER BY created_at DESC, id DESC LIMIT 2000) recent",
        )
        .bind(owner)
        .bind(repo)
        .fetch_all()
        .await
        .map_err(failed)?;
    let events: Vec<_> = events
        .into_iter()
        .map(|(category, path, rejected)| Judged {
            category,
            path,
            rejected,
        })
        .collect();
    let rules = patterns(&events);
    for rule in &rules {
        upsert(tx, owner, repo, rule).await?;
    }
    // Findings count as accepted only once merged, so a suggestion can turn out wrong.
    // One that the latest findings no longer support is not worth a decision either.
    let waiting: Vec<(i32, String, String)> = tx
        .query_as(
            "SELECT id, category, path_pattern FROM rules WHERE owner=$1 AND repo=$2 \
             AND state='suggested' AND source='reject_pattern'",
        )
        .bind(owner)
        .bind(repo)
        .fetch_all()
        .await
        .map_err(failed)?;
    for (id, category, pattern) in waiting {
        if !rules
            .iter()
            .any(|r| r.category == category && r.pattern == pattern)
        {
            // An admin may have just approved it.
            tx.query("DELETE FROM rules WHERE id=$1 AND state='suggested'")
                .bind(id)
                .execute()
                .await
                .map_err(failed)?;
        }
    }
    Ok(())
}

/// New rules wait for an admin, and existing ones keep their state. Once somebody
/// decided on a rule, its text no longer changes.
async fn upsert(tx: &mut Transaction, owner: &str, repo: &str, rule: &Suggestion) -> Result<()> {
    let now = now()?;
    let known = tx
        .query(
            "UPDATE rules SET sample_count=$7, \
         content=CASE WHEN state='suggested' THEN $5 ELSE content END, \
         source=CASE WHEN state='suggested' THEN $6 ELSE source END, \
         updated_at=CASE WHEN state='suggested' THEN $8 ELSE updated_at END \
         WHERE owner=$1 AND repo=$2 AND category=$3 AND path_pattern=$4 AND source<>'manual'",
        )
        .bind(owner)
        .bind(repo)
        .bind(&rule.category)
        .bind(&rule.pattern)
        .bind(text(&rule.text))
        .bind(rule.source)
        .bind(int(rule.samples))
        .bind(now)
        .execute()
        .await
        .map_err(failed)?;
    if known > 0 {
        return Ok(());
    }
    tx.query(
        "INSERT INTO rules (owner, repo, category, path_pattern, content, source, \
         sample_count, created_at, updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$8)",
    )
    .bind(owner)
    .bind(repo)
    .bind(&rule.category)
    .bind(&rule.pattern)
    .bind(text(&rule.text))
    .bind(rule.source)
    .bind(int(rule.samples))
    .bind(now)
    .execute()
    .await
    .map(|_| ())
    .map_err(failed)
}

impl Progress {
    fn merge(&mut self, review: &Record) {
        self.reviewed.extend(review.reviewed_paths.iter().cloned());
        self.remaining.extend(review.skipped_paths.iter().cloned());
        // A failed file needs another pass even if an older commit covered it.
        for path in &review.failed_paths {
            self.reviewed.remove(path);
            self.remaining.insert(path.clone());
        }
        self.remaining.retain(|path| !self.reviewed.contains(path));
        self.passes = self.passes.saturating_add(1);
    }
}

async fn load(tx: &mut Transaction, pr: &PullRequest) -> Result<Option<Progress>> {
    let (owner, repo, number) = raw_coordinates(pr)?;
    let row: Option<(String, String, String, i32)> = tx.query_as(
        sql!("SELECT reviewed_paths, skipped_paths, last_reviewed_sha, chunk_index FROM pr_review_progress \
         WHERE platform=$1 AND owner=$2 AND repo=$3 AND pr_number=$4", [" FOR UPDATE",""]),
    )
    .bind(pr.platform.as_str())
    .bind(owner)
    .bind(repo)
    .bind(number)
    .fetch_optional()
    .await
    .map_err(failed)?;
    let Some((reviewed, remaining, commit, passes)) = row else {
        return Ok(None);
    };
    let paths = |raw: &str| serde_json::from_str(raw).map_err(|_| "invalid stored progress");
    Ok(Some(Progress {
        reviewed: paths(&reviewed)?,
        remaining: paths(&remaining)?,
        commit,
        passes,
    }))
}
