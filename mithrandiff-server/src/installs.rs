//! Follows where the App is installed and tells open dashboards, which ask what
//! to do with new and uninstalled repositories.
use crate::db::Transaction;
use crate::db::sql;
use crate::{
    Result, Shared,
    dashboard::{App, Failure, Reply, done, missing, store},
    github::valid_name,
    pages::read,
    push::{READS, each},
    store::{Store, failed, int, now},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures_util::stream::unfold;
use mithrandiff_core::index::Scope;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, convert::Infallible, sync::Arc};
use tokio::sync::{broadcast::error::RecvError, watch};

pub(crate) enum Change {
    /// Names of repositories, and whether they are private if known.
    Added(&'static str, i32, Vec<(String, Option<bool>)>),
    Removed(Vec<String>),
    /// The installation and whose it was.
    Uninstalled(i32, String),
    /// The owner, the old name and the new one.
    Renamed(String, String, String),
    /// Events may have been missed while the server was stopped.
    Started,
}

fn repos(list: &Value) -> Vec<(String, Option<bool>)> {
    let list = list.as_array().into_iter().flatten();
    list.filter_map(|repo| {
        let name = repo["full_name"].as_str()?;
        let (owner, short) = name.split_once('/')?;
        let valid = valid_name(owner) && valid_name(short);
        valid.then(|| (name.into(), repo["private"].as_bool()))
    })
    .collect()
}

impl Change {
    /// None if there is nothing to do.
    pub fn read(body: &[u8]) -> Option<Self> {
        let data: Value = serde_json::from_slice(body).ok()?;
        let installation = &data["installation"];
        let id = installation["id"].as_i64()?.try_into().ok()?;
        // The actions of both events differ.
        Some(match data["action"].as_str()? {
            "created" => Self::Added("install_created", id, repos(&data["repositories"])),
            "added" => Self::Added("repos_added", id, repos(&data["repositories_added"])),
            "removed" => {
                let gone = repos(&data["repositories_removed"]);
                Self::Removed(gone.into_iter().map(|(name, _)| name).collect())
            }
            "deleted" => {
                let owner = installation["account"]["login"].as_str();
                Self::Uninstalled(id, owner.unwrap_or("unknown").into())
            }
            _ => return None,
        })
    }

    /// The same for events about a repository, of which only new names matter.
    pub fn renamed(body: &[u8]) -> Option<Self> {
        let data: Value = serde_json::from_slice(body).ok()?;
        let repo = &data["repository"];
        let name = |value: &Value| Some(value.as_str().filter(|n| valid_name(n))?.to_owned());
        let owner = name(&repo["owner"]["login"])?;
        let old = name(&data["changes"]["repository"]["name"]["from"])?;
        let new = name(&repo["name"])?;
        (data["action"] == "renamed" && old != new).then_some(Self::Renamed(owner, old, new))
    }
}

pub(crate) async fn run(shared: Arc<Shared>, change: Change, mut alive: watch::Receiver<()>) {
    // The page asks about pending repositories when it opens, so nothing is
    // lost if this stops early.
    let result = tokio::select! {
        biased;
        _ = alive.changed() => return,
        result = apply(&shared, change) => result,
    };
    if let Err(reason) = result {
        eprintln!("Mithrandiff list of repositories not updated: {reason}");
    }
}

async fn apply(shared: &Arc<Shared>, change: Change) -> Result<()> {
    let store = shared.store.as_ref().ok_or("missing database")?;
    // Nobody may be watching, which is not an error.
    let announce = |event, data: Value| drop(shared.events.send((event, data.to_string())));
    match change {
        Change::Added(event, id, repos) => {
            let mut new = vec![];
            for (repo, private) in repos {
                let pending = store.register(&repo, id, private).await?;
                shared.history.add(repo.clone(), u64::try_from(id).ok());
                if pending {
                    new.push(repo);
                }
            }
            if new.is_empty() {
                return Ok(());
            }
            let uncounted = new.iter().map(|repo| (repo.clone(), id)).collect();
            count_all(shared, uncounted).await?;
            announce(event, json!({"installation_id":id,"repos":new}));
        }
        Change::Removed(repos) => store.unregister(&repos).await?,
        Change::Uninstalled(id, owner) => {
            store.uninstalled(id, &owner).await?;
            announce(
                "uninstall_pending",
                json!({"installation_id":id,"owner":owner}),
            );
        }
        Change::Renamed(owner, old, new) => {
            // An index run would go on writing under the old name.
            let turn = shared.indexing.acquire().await;
            let _turn = turn.map_err(|_| "indexing stopped")?;
            store.rename(&owner, &old, &new).await?;
        }
        Change::Started => drop(synchronize(shared, false).await?),
    }
    Ok(())
}

/// Compare the list with where the App is installed. Returns how many repositories
/// there are and how many were taken off the list, which needs `prune`.
async fn synchronize(shared: &Arc<Shared>, prune: bool) -> Result<(usize, u64)> {
    let store = shared.store.as_ref().ok_or("missing database")?;
    // Read first, so that one added in the meantime is not taken for a removed one.
    let known: Vec<(String, i32)> = store
        .pool
        .query_as("SELECT owner||'/'||repo, installation_id FROM repos WHERE platform=$1")
        .bind(store.platform.as_str())
        .fetch_all()
        .await
        .map_err(failed)?;
    if shared.github.is_forgejo() {
        let token = shared.github.token(None).await?;
        let listed = shared.github.forgejo_list("user/repos", &token).await?;
        let mut found = BTreeSet::new();
        for (repo, private) in repos(&listed.into()) {
            store.register(&repo, 0, private).await?;
            found.insert(repo);
        }
        count_all(shared, store.uncounted(&found).await?).await?;
        return Ok((found.len(), 0));
    }
    let installations = shared.github.installations().await?;
    let mut found = BTreeSet::new();
    let mut read = vec![];
    for &id in &installations {
        let listed = match shared.github.installed(id).await {
            Ok(listed) => repos(&listed.into()),
            Err(reason) => {
                eprintln!("Mithrandiff repositories of installation {id} not listed: {reason}");
                continue;
            }
        };
        for (repo, private) in listed {
            store.register(&repo, id, private).await?;
            found.insert(repo);
        }
        read.push(id);
    }
    // Before the prompt, which shows the cost only once.
    count_all(shared, store.uncounted(&found).await?).await?;
    // An empty list is more likely a mistake than the end of every installation.
    if !prune || found.is_empty() {
        return Ok((found.len(), 0));
    }
    let all_read = read.len() == installations.len();
    let gone = known
        .into_iter()
        .filter(|(repo, id)| !found.contains(repo) && (read.contains(id) || all_read));
    let gone: Vec<_> = gone.map(|(repo, _)| repo).collect();
    Ok((found.len(), store.prune_repos(&gone).await?))
}

/// Count the files of new repositories, for the estimate.
async fn count_all(shared: &Arc<Shared>, repos: Vec<(String, i32)>) -> Result<()> {
    let counted = each(repos, READS, |(repo, id)| {
        let shared = shared.clone();
        async move {
            if let Err(reason) = count(&shared, &repo, id).await {
                eprintln!("Mithrandiff files not counted for {repo}: {reason}");
            }
        }
    });
    counted.await.map(|_| ())
}

/// Store how many files an index would cover, for the estimate.
async fn count(shared: &Shared, repo: &str, installation: i32) -> Result<()> {
    let github = &shared.github;
    let settings = shared.settings(repo).await;
    let scope = Scope::new(&settings.config.filter.exclude_patterns)?;
    let token = github.token(u64::try_from(installation).ok()).await?;
    let branch = github.default_branch(repo, &token).await?;
    let Some(at) = github.snapshot(repo, &branch, &token).await? else {
        return Ok(()); // It is empty.
    };
    let files = github.files(repo, &at, &token).await?;
    let files = files.iter().filter(|path| scope.contains(path)).count();
    let store = shared.store.as_ref().ok_or("missing database")?;
    store.set_file_count(repo, files).await
}

/// Every other table with an owner and a repository. `test_indexing.py` checks that
/// none is missing.
const RENAMED: [&str; 20] = [
    "files",
    "symbols",
    "imports",
    "symbol_refs",
    "directories",
    "external_refs",
    "review_events",
    "review_comments",
    "review_runs",
    "pr_replies",
    "pr_fingerprints",
    "review_context",
    "feedback_events",
    "learned_rules",
    "package_manifests",
    "vulnerabilities",
    "contributions",
    "pull_requests",
    "pr_reviewers",
    "rules",
];

/// Clear skipped webhooks with one of these scopes. The marks stop decisions
/// still under way from coming back, also in Python.
async fn forget(tx: &mut Transaction, scopes: &[String]) -> Result<()> {
    let hashes: Vec<_> = scopes
        .iter()
        .map(|scope| hex::encode(Sha256::digest(scope)))
        .collect();
    let now = now()?;
    tx.query("DELETE FROM webhook_skip_deletions WHERE deleted_at < $1 - 86400")
        .bind(now)
        .execute()
        .await
        .map_err(failed)?;
    tx.query(
        "INSERT INTO webhook_skip_deletions (scope_hash, deleted_at) \
         SELECT DISTINCT scope, $2 FROM unnest($1::text[]) scope \
         ON CONFLICT (scope_hash) DO UPDATE SET deleted_at=EXCLUDED.deleted_at",
    )
    .sqlite(
        "INSERT INTO webhook_skip_deletions(scope_hash, deleted_at)
             SELECT DISTINCT value, $2 FROM json_each($1) WHERE true
             ON CONFLICT(scope_hash) DO UPDATE SET deleted_at=excluded.deleted_at",
    )
    .array(hashes)
    .bind(now)
    .execute()
    .await
    .map_err(failed)?;
    Ok(())
}

/// Keeps new skips out until the marks are visible.
const LOCK: &str = "LOCK TABLE webhook_skips IN SHARE ROW EXCLUSIVE MODE";

impl Store {
    /// Add a repository or update its installation. True if nobody decided yet
    /// whether to index it.
    async fn register(&self, repo: &str, installation: i32, private: Option<bool>) -> Result<bool> {
        let (owner, repo) = repo.split_once('/').ok_or("invalid repository")?;
        self.pool
            .query_scalar(sql!(
                "INSERT INTO repos (platform, owner, repo, installation_id, private) \
             VALUES ($1,$2,$3,$4,$5) ON CONFLICT (platform, owner, repo) DO UPDATE SET \
             installation_id=EXCLUDED.installation_id, updated_at=",
                now,
                ", \
             private=coalesce(EXCLUDED.private, repos.private) \
             RETURNING status='pending' AND index_mode<>'none'"
            ))
            .bind(self.platform.as_str())
            .bind(owner)
            .bind(repo)
            .bind(installation)
            .bind(private)
            .fetch_one()
            .await
            .map_err(failed)
    }

    async fn set_file_count(&self, repo: &str, files: usize) -> Result<()> {
        let query = self.pool.query(
            "UPDATE repos SET file_count_estimate=$3 WHERE platform=$1 AND owner||'/'||repo=$2",
        );
        let query = query
            .bind(self.platform.as_str())
            .bind(repo)
            .bind(int(files));
        query.execute().await.map(|_| ()).map_err(failed)
    }

    /// Those of these repositories that the prompt offers without an estimate.
    async fn uncounted(&self, repos: &BTreeSet<String>) -> Result<Vec<(String, i32)>> {
        let query = self.pool.query_as(
            sql!("SELECT owner||'/'||repo, installation_id FROM repos WHERE platform=$1 \
             AND owner||'/'||repo", [list "$2"], " AND status='pending' AND index_mode<>'none' \
             AND coalesce(file_count_estimate, 0)=0"),
        );
        let repos: Vec<_> = repos.iter().map(String::as_str).collect();
        let query = query.bind(self.platform.as_str()).array(repos);
        query.fetch_all().await.map_err(failed)
    }

    /// Take repositories off the list that the App can no longer read, unless an
    /// admin still has to decide about their data. Everything else stays.
    async fn prune_repos(&self, repos: &[String]) -> Result<u64> {
        let query = self.pool.query(
            sql!("DELETE FROM repos WHERE platform=$1 AND owner||'/'||repo", [list "$2"], " \
             AND installation_id NOT IN (SELECT installation_id FROM pending_uninstalls)"),
        );
        let done = query
            .bind(self.platform.as_str())
            .array(repos)
            .execute()
            .await;
        done.map_err(failed)
    }

    /// Move everything about a repository to its new name, or nothing if there is
    /// already something in its place.
    async fn rename(&self, owner: &str, old: &str, new: &str) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(failed)?;
        let row = "platform='github' AND owner=$1 AND repo";
        let mut statements = vec![
            // The list may already have the new name, which was not indexed yet.
            format!(
                "DELETE FROM repos WHERE {row}=$3 AND status='pending' \
                 AND EXISTS (SELECT 1 FROM repos WHERE {row}=$2)"
            ),
            format!(
                "UPDATE repos SET repo=$3 WHERE {row}=$2 \
                 AND NOT EXISTS (SELECT 1 FROM repos WHERE {row}=$3)"
            ),
            format!("DELETE FROM repos WHERE {row}=$2 AND $3<>''"),
            format!("UPDATE pr_review_progress SET repo=$3 WHERE {row}=$2"),
        ];
        for table in RENAMED {
            statements.push(format!(
                "UPDATE {table} SET repo=$3 WHERE owner=$1 AND repo=$2"
            ));
        }
        statements.push(
            "DELETE FROM index_runs WHERE owner=$1 AND repo=$3 \
             AND EXISTS (SELECT 1 FROM index_runs WHERE owner=$1 AND repo=$2)"
                .into(),
        );
        statements.push("UPDATE index_runs SET repo=$3 WHERE owner=$1 AND repo=$2".into());
        for (end, other) in [
            ("source_repo", "target_repo"),
            ("target_repo", "source_repo"),
        ] {
            // A decision under the new name wins.
            statements.push(format!(
                "DELETE FROM relationship_overrides AS o WHERE {end}=$1||'/'||$2 AND EXISTS \
                 (SELECT 1 FROM relationship_overrides n WHERE n.{end}=$1||'/'||$3 \
                 AND n.{other}=o.{other})"
            ));
            for table in ["relationship_overrides", "custom_edges"] {
                statements.push(format!(
                    "UPDATE {table} SET {end}=$1||'/'||$3 WHERE {end}=$1||'/'||$2"
                ));
            }
        }
        for statement in statements {
            tx.query(sqlx::AssertSqlSafe(statement))
                .bind(owner)
                .bind(old)
                .bind(new)
                .execute()
                .await
                .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }

    /// Take repositories off the list. As in Python, their reviews and index
    /// stay in the database.
    async fn unregister(&self, repos: &[String]) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(failed)?;
        if matches!(tx, Transaction::Pg(_)) {
            tx.query(LOCK).execute().await.map_err(failed)?;
        }
        let scopes: Vec<_> = repos
            .iter()
            .map(|r| format!("{}:{r}", self.platform.as_str()))
            .collect();
        forget(&mut tx, &scopes).await?;
        for query in [
            sql!("DELETE FROM webhook_skips WHERE platform=$1 AND repository", [list "$2"]),
            sql!("DELETE FROM repos WHERE platform=$1 AND owner||'/'||repo", [list "$2"]),
        ] {
            let query = tx.query(query).bind(self.platform.as_str()).array(repos);
            query.execute().await.map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }

    /// Remember to ask what to do with the data.
    async fn uninstalled(&self, installation: i32, owner: &str) -> Result<()> {
        let query = self.pool.query(
            "INSERT INTO pending_uninstalls (installation_id, owner) VALUES ($1,$2) \
             ON CONFLICT (installation_id) DO NOTHING",
        );
        let query = query.bind(installation).bind(crate::store::text(owner));
        query.execute().await.map(|_| ()).map_err(failed)
    }

    /// Take an installation's repositories off the list. Returns how many.
    async fn remove_installation(&self, id: i32) -> Result<u64> {
        let mut tx = self.pool.begin().await.map_err(failed)?;
        if matches!(tx, Transaction::Pg(_)) {
            tx.query(LOCK).execute().await.map_err(failed)?;
        }
        let names: Vec<String> = tx
            .query_scalar(
                "SELECT owner||'/'||repo FROM repos WHERE platform=$1 AND installation_id=$2",
            )
            .bind(self.platform.as_str())
            .bind(id)
            .fetch_all()
            .await
            .map_err(failed)?;
        let names: Vec<_> = names.iter().map(|name| name.to_lowercase()).collect();
        // A skip without an installation belongs to the repository.
        let mut scopes = vec![format!("installation:{id}")];
        scopes.extend(names.iter().map(|name| format!("legacy:{name}")));
        forget(&mut tx, &scopes).await?;
        tx.query(
            sql!("DELETE FROM webhook_skips WHERE platform=$1 AND (installation_id=$2 \
             OR (installation_id IS NULL AND lower(repository)", [list "$3"], "))"),
        )
        .bind(self.platform.as_str())
        .bind(id)
        .array(names)
        .execute()
        .await
        .map_err(failed)?;
        let removed = tx
            .query("DELETE FROM repos WHERE platform=$1 AND installation_id=$2")
            .bind(self.platform.as_str())
            .bind(id)
            .execute()
            .await
            .map_err(failed)?;
        tx.query("DELETE FROM pending_uninstalls WHERE installation_id=$1")
            .bind(id)
            .execute()
            .await
            .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(removed)
    }
}

async fn pending(State(app): State<App>) -> Reply {
    let query = store(&app)?.pool.query_scalar::<Value>(sql!(
        "SELECT ",
        object,
        "('installation_id', installation_id, 'owner', owner) \
         FROM pending_uninstalls ORDER BY created_at"
    ));
    Ok(Json(read(query.fetch_all()).await?).into_response())
}

async fn keep(State(app): State<App>, Path(id): Path<i32>) -> Reply {
    let query = store(&app)?
        .pool
        .query("DELETE FROM pending_uninstalls WHERE installation_id=$1")
        .bind(id);
    read(query.execute()).await?;
    done()
}

async fn delete(State(app): State<App>, Path(id): Path<i32>) -> Reply {
    // Repositories without a known installation have 0.
    let removed = if id > 0 {
        store(&app)?.remove_installation(id).await?
    } else {
        0
    };
    Ok(Json(json!({"ok":true,"removed":removed})).into_response())
}

/// The dashboard asks for this when an admin opens it.
async fn sync(State(app): State<App>) -> Reply {
    // A read-only trial must not change the list of repositories.
    if !app.publish {
        return Err(missing().await);
    }
    if !app.github.needs_installation() && !app.github.is_forgejo() {
        let reason = "GitHub App not configured".into();
        return Err(Failure(StatusCode::BAD_REQUEST, "detail", reason));
    }
    let (synced, removed) = synchronize(&app, true).await?;
    let body = json!({"synced":synced,"removed":removed,"installations_reachable":true});
    Ok(Json(body).into_response())
}

async fn events(State(app): State<App>) -> impl IntoResponse {
    let stream = unfold(app.events.subscribe(), |mut events| async move {
        loop {
            match events.recv().await {
                Ok((name, data)) => {
                    let event = Event::default().event(name).data(data);
                    return Some((Ok::<_, Infallible>(event), events));
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    });
    // nginx would hold events back.
    let headers = [("X-Accel-Buffering", "no")];
    (headers, Sse::new(stream).keep_alive(KeepAlive::default()))
}

pub(crate) fn admin_routes() -> Router<App> {
    Router::new()
        .route("/api/repos/sync", post(sync))
        .route("/api/uninstalls/{id}/keep", post(keep))
        .route("/api/uninstalls/{id}/delete", post(delete))
}

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/uninstalls/pending", get(pending))
        .route("/api/events", get(events))
}
