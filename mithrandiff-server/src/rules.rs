//! The rules reviews follow, and the review settings of one repository. Everyone
//! can read them and suggest rules, and admins change them.
use crate::db::sql;
use crate::{
    Result, analysis,
    dashboard::{App, Body, Failure, Reply, done, missing, store},
    indexing::{self, Extent},
    pages::{not_found, policy, preferred, read, registered},
    settings::stored,
    store::{Store, User, now, text},
    webhook::patterns,
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, put},
};
use mithrandiff_core::{
    index::Scope,
    technology::{self, Projects},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

macro_rules! rule_repo {
    () => {
        "'owner', CASE WHEN substr(owner,1,8)='_gitlab/' THEN substr(owner,9)
            WHEN substr(owner,1,9)='_forgejo/' THEN substr(owner,10)
            WHEN substr(owner,1,11)='_bitbucket/' THEN substr(owner,12)
            ELSE owner END, 'repo', repo"
    };
}

/// Selects a repository by owner, name and preferred platform.
macro_rules! this_repo {
    () => {
        concat!(
            " WHERE owner=$1 AND repo=$2 AND platform=(SELECT platform FROM repos \
             WHERE owner=$1 AND repo=$2",
            preferred!(),
            ")"
        )
    };
}

/// A rule without the platform its owner is stored under.
macro_rules! shown {
    () => {
        concat!(
            "('id', id, ",
            rule_repo!(),
            ",
         'title', title, 'content', content, 'text', text, 'state', state, 'source', source, \
         'category', category, 'path_pattern', path_pattern, 'technologies', technologies, \
         'sample_count', sample_count, 'created_by', created_by, 'updated_at', updated_at)"
        )
    };
}

/// The same as Python's learning, for MCP clients.
macro_rules! learned {
    ($active:literal $(,$extra:expr)?) => {
        concat!("('id', id, 'rule_text', text, 'source_signal', source, \
         'category', category, 'path_pattern', path_pattern, 'sample_count', sample_count, \
         'active', ", $active, ", 'status', CASE state WHEN 'suggested' THEN 'pending' \
         WHEN 'active' THEN 'approved' ELSE 'rejected' END, 'created_by', created_by, \
         'updated_at', updated_at, 'technologies', technologies", $($extra,)? ")")
    };
}

type Checked<T> = std::result::Result<T, Failure>;

pub(crate) fn admin(user: &User) -> Checked<()> {
    if user.admin {
        return Ok(());
    }
    let message = "Admin access required".into();
    Err(Failure(StatusCode::FORBIDDEN, "detail", message))
}

fn number(id: &str) -> Checked<i32> {
    id.parse()
        .or_else(|_| not_found("There is nothing with this ID".into()))
}

/// The owner that rows of this repository are stored under.
async fn owner_key(store: &Store, owner: &str, repo: &str) -> Checked<String> {
    match registered(store, owner, repo).await? {
        Some((key, ..)) => Ok(key),
        None => not_found(format!("Repo {owner}/{repo} not found")),
    }
}

/// The owner and repository before this.
fn under<'a>(path: &'a str, view: &str) -> Option<(&'a str, &'a str)> {
    path.strip_suffix(view)?.rsplit_once('/')
}

pub(crate) async fn create(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(path): Path<String>,
    Query(extent): Query<Extent>,
    body: Checked<Body<Value>>,
) -> Reply {
    if let Some((owner, repo)) = under(&path, "/analysis") {
        admin(&user)?;
        let Body(body) = body?;
        return analysis::start(&app, &user, (owner, repo), parse(body)?).await;
    }
    if let Some((owner, repo)) = under(&path, "/analysis/issues") {
        admin(&user)?;
        let Body(body) = body?;
        return analysis::issues(&app, owner, repo, parse(body)?).await;
    }
    if let Some((owner, repo)) = under(&path, "/analysis/close") {
        admin(&user)?;
        let Body(body) = body?;
        return analysis::close(&app, owner, repo, parse(body)?).await;
    }
    let Some((owner, repo)) = indexing::split(&path) else {
        return Err(missing().await);
    };
    admin(&user)?;
    indexing::index(&app, owner, repo, extent.full).await
}

fn parse<T: for<'a> Deserialize<'a>>(body: Value) -> Checked<T> {
    serde_json::from_value(body).map_err(|_| {
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        Failure(status, "detail", "Invalid request body".into())
    })
}

pub(crate) async fn update(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(path): Path<String>,
    body: Checked<Body<Value>>,
) -> Reply {
    if let Some((path, view @ ("branch-policy" | "scope"))) = path.rsplit_once('/')
        && let Some((owner, repo)) = path.rsplit_once('/')
    {
        admin(&user)?;
        let (store, Body(body)) = (store(&app)?, body?);
        return match view {
            "scope" => {
                let saved = set_scope(store, owner, repo, body).await;
                // If the database fails next, nothing may use the old exclusions.
                app.known.lock().unwrap().remove(&format!("{owner}/{repo}"));
                saved
            }
            _ => set_policy(store, owner, repo, &body).await,
        };
    }
    Err(missing().await)
}

pub(crate) async fn remove(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(path): Path<String>,
) -> Reply {
    if let Some((owner, repo)) = under(&path, "/analysis") {
        admin(&user)?;
        return analysis::cancel(&app, owner, repo);
    }
    let Some((owner, repo)) = indexing::split(&path) else {
        return Err(missing().await);
    };
    admin(&user)?;
    indexing::cancel(&app, owner, repo)
}

async fn set_policy(store: &Store, owner: &str, repo: &str, body: &Value) -> Reply {
    let refuse = |status, reason: &str| Err(Failure(status, "detail", reason.into()));
    let bad = StatusCode::BAD_REQUEST;
    let mut policy = match (policy(body), body["mode"].as_str()) {
        (Some(policy), _) => policy,
        (None, Some("override")) if body["branches"].is_null() => {
            return refuse(bad, "An override needs at least one branch pattern");
        }
        (None, Some("override")) => {
            return refuse(bad, "Branch patterns must be a list of non-empty strings");
        }
        _ => return refuse(StatusCode::UNPROCESSABLE_ENTITY, "Invalid request body"),
    };
    let branches: Vec<String> = parse(policy["branches"].take())?;
    if policy["mode"] == "override" && branches.is_empty() {
        return refuse(bad, "An override needs at least one branch pattern");
    }
    // Python takes any text. Reviews here would ignore the whole policy.
    if let Err(reason) = patterns(&branches) {
        return refuse(bad, reason);
    }
    policy["branches"] = json!(branches);
    let query = store
        .pool
        .query(concat!(
            "UPDATE repos SET base_branch_policy=$4",
            this_repo!()
        ))
        .bind(owner)
        .bind(repo)
        .bind(store.platform.as_str())
        .bind(text(&policy.to_string()));
    if read(query.execute()).await? == 0 {
        return not_found("Repository not registered with this Mithrandiff instance".into());
    }
    Ok(Json(policy).into_response())
}

/// What an admin set for the files and technologies of a repository.
#[derive(Default, Deserialize, Serialize)]
struct Choices {
    /// On top of `filter.exclude_patterns`.
    exclude_patterns: Vec<String>,
    /// Any other technology is detected.
    technologies: BTreeMap<String, bool>,
}

/// Those choices, and for admins what its latest files show it uses. That asks
/// GitHub each time, and all reviews share its request limit.
pub(crate) async fn scope(app: &App, user: &User, owner: &str, repo: &str) -> Reply {
    let store = store(app)?;
    let query = store
        .pool
        .query_as::<(String, String, Option<i32>)>(concat!(
            "SELECT exclude_patterns, technologies, installation_id FROM repos",
            this_repo!()
        ))
        .bind(owner)
        .bind(repo)
        .bind(store.platform.as_str());
    let Some((excluded, technologies, installation)) = read(query.fetch_optional()).await? else {
        return not_found(format!("Repo {owner}/{repo} not found"));
    };
    // An empty form would hide the damage, and saving it would lose the exclusions.
    let damaged = |_| {
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        let message = "The stored scope of this repository is damaged";
        Failure(status, "detail", message.into())
    };
    let choices = Choices {
        exclude_patterns: stored(Some(&excluded)).map_err(damaged)?,
        technologies: stored(Some(&technologies)).map_err(damaged)?,
    };
    if !user.admin {
        return Ok(Json(choices).into_response());
    }
    let name = format!("{owner}/{repo}");
    let installation = installation.and_then(|id| u64::try_from(id).ok());
    let detected = match app.github.latest_files(&name, installation).await {
        Ok(files) => {
            let files = files.unwrap_or_default();
            let projects = Projects::find(files.iter().map(String::as_str));
            Some(projects.detected(files.iter().map(String::as_str)))
        }
        Err(reason) => {
            eprintln!("Mithrandiff technologies not detected for {name}: {reason}");
            None
        }
    };
    let mut body = json!(choices);
    body["detected"] = json!(detected);
    Ok(Json(body).into_response())
}

async fn set_scope(store: &Store, owner: &str, repo: &str, body: Value) -> Reply {
    let mut choices: Choices = parse(body)?;
    for pattern in &mut choices.exclude_patterns {
        *pattern = text(pattern.trim()).to_string();
    }
    choices
        .exclude_patterns
        .retain(|pattern| !pattern.is_empty());
    if let Err(reason) = Scope::new(&choices.exclude_patterns) {
        return Err(Failure(StatusCode::BAD_REQUEST, "detail", reason.into()));
    }
    for name in choices.technologies.keys() {
        known(name)?;
    }
    let query = store
        .pool
        .query(concat!(
            "UPDATE repos SET exclude_patterns=$4, technologies=$5",
            this_repo!()
        ))
        .bind(owner)
        .bind(repo)
        .bind(store.platform.as_str())
        .bind(json!(choices.exclude_patterns).to_string())
        .bind(json!(choices.technologies).to_string());
    if read(query.execute()).await? == 0 {
        return not_found("Repository not registered with this Mithrandiff instance".into());
    }
    Ok(Json(choices).into_response())
}

fn known(technology: &str) -> Checked<()> {
    if technology::known(technology) {
        return Ok(());
    }
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    Err(Failure(status, "detail", "Unknown technology".into()))
}

#[derive(Deserialize)]
struct Wanted {
    #[serde(default)]
    state: String,
}

async fn rules(State(app): State<App>, Query(wanted): Query<Wanted>) -> Reply {
    let query = store(&app)?
        .pool
        .query_scalar::<Value>(sql!(
            "SELECT ",
            object,
            shown!(),
            " FROM rules WHERE state<>'deleted' AND ($1='' OR state=$1) ORDER BY updated_at DESC, id DESC"
        ))
        .bind(wanted.state);
    Ok(Json(read(query.fetch_all()).await?).into_response())
}

/// A rule for one repository, or for all of them without an owner.
#[derive(Deserialize)]
struct Rule {
    #[serde(default)]
    owner: String,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    /// Only for these, or for any file if empty.
    #[serde(default)]
    technologies: BTreeSet<String>,
}

/// As stored for a rule.
fn joined(technologies: &BTreeSet<String>) -> Checked<String> {
    for name in technologies {
        known(name)?;
    }
    let names: Vec<_> = technologies.iter().map(String::as_str).collect();
    Ok(names.join(","))
}

fn empty() -> Failure {
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    Failure(status, "detail", "The rule is empty".into())
}

impl Rule {
    /// The owner to store it under.
    async fn key(&self, store: &Store) -> Checked<String> {
        if self.title.trim().is_empty() && self.content.trim().is_empty() {
            return Err(empty());
        }
        if self.owner.is_empty() && self.repo.is_empty() {
            return Ok(String::new());
        }
        owner_key(store, &self.owner, &self.repo).await
    }
}

async fn create_rule(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Body(rule): Body<Rule>,
) -> Reply {
    let store = store(&app)?;
    let query = store
        .pool
        .query_scalar::<Value>(sql!(
            "INSERT INTO rules (owner, repo, title, content, state, created_by, created_at, \
         updated_at, technologies) VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $8) RETURNING ",
            object,
            shown!()
        ))
        .bind(rule.key(store).await?)
        .bind(&rule.repo)
        .bind(text(rule.title.trim()))
        .bind(text(rule.content.trim()))
        .bind(first_state(&user))
        .bind(&user.name)
        .bind(now()?)
        .bind(joined(&rule.technologies)?);
    Ok(Json(read(query.fetch_one()).await?).into_response())
}

/// Anyone may suggest a rule. It has no effect until an admin approves it.
fn first_state(user: &User) -> &'static str {
    if user.admin { "active" } else { "suggested" }
}

fn found(row: Option<Value>) -> Reply {
    match row {
        Some(row) => Ok(Json(row).into_response()),
        None => not_found("Rule not found".into()),
    }
}

async fn update_rule(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(id): Path<i32>,
    Body(rule): Body<Rule>,
) -> Reply {
    let store = store(&app)?;
    // One statement, so nobody can edit their rule just after it was approved.
    let query = store
        .pool
        .query_scalar::<Value>(sql!(
            "UPDATE rules SET owner=$2, repo=$3, title=$4, content=$5, updated_at=$6, \
         technologies=$9 \
         WHERE id=$1 AND state<>'deleted' AND ($7 OR (created_by=$8 AND state='suggested')) RETURNING ",
            object,
            shown!()
        ))
        .bind(id)
        .bind(rule.key(store).await?)
        .bind(&rule.repo)
        .bind(text(rule.title.trim()))
        .bind(text(rule.content.trim()))
        .bind(now()?)
        .bind(user.admin)
        .bind(&user.name)
        .bind(joined(&rule.technologies)?);
    let row = read(query.fetch_optional()).await?;
    if row.is_none() {
        admin(&user)?;
    }
    found(row)
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Switch {
    Active,
    Off,
}

#[derive(Deserialize)]
struct Decision {
    state: Switch,
}

async fn decide_rule(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(id): Path<i32>,
    Body(decision): Body<Decision>,
) -> Reply {
    admin(&user)?;
    let query = store(&app)?
        .pool
        .query_scalar::<Value>(sql!(
            "UPDATE rules SET state=$2, updated_at=$3 WHERE id=$1 AND state<>'deleted' RETURNING ",
            object,
            shown!()
        ))
        .bind(id)
        .bind(match decision.state {
            Switch::Active => "active",
            Switch::Off => "off",
        })
        .bind(now()?);
    found(read(query.fetch_optional()).await?)
}

async fn delete_rule(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(id): Path<i32>,
) -> Reply {
    admin(&user)?;
    let pool = &store(&app)?.pool;
    let written = pool.query("DELETE FROM rules WHERE id=$1 AND source='manual'");
    if read(written.bind(id).execute()).await? == 0 {
        // The feedback behind a suggestion stays, and would lead to the same one again.
        let suggested = pool.query("UPDATE rules SET state='deleted' WHERE id=$1");
        read(suggested.bind(id).execute()).await?;
    }
    done()
}

#[derive(Deserialize)]
struct Filter {
    limit: Option<i64>,
    #[serde(default)]
    status: String,
}

/// The rules of repositories, as MCP clients know them.
async fn learnings(State(app): State<App>, Query(filter): Query<Filter>) -> Reply {
    let query = store(&app)?
        .pool
        .query_scalar::<Value>(sql!(
            "SELECT ",
            object,
            [
                learned!("state<>'off'", concat!(", ", rule_repo!())),
                learned!(
                    "json(CASE WHEN state<>'off' THEN 'true' ELSE 'false' END)",
                    concat!(", ", rule_repo!())
                )
            ],
            " FROM rules WHERE repo<>'' AND state<>'deleted' AND ($1='' OR state=$1) ORDER BY updated_at DESC, id DESC \
         LIMIT $2"
        ))
        .bind(match filter.status.as_str() {
            "pending" => "suggested",
            "approved" => "active",
            "rejected" => "off",
            other => other,
        })
        .bind(filter.limit.unwrap_or(500).clamp(1, 2000));
    Ok(Json(read(query.fetch_all()).await?).into_response())
}

/// The learning at `owner/repo/id`, with its repository.
struct Learning<'a> {
    store: &'a Store,
    key: String,
    repo: &'a str,
    id: i32,
}

impl<'a> Learning<'a> {
    async fn at(app: &'a App, path: &'a str) -> Checked<(&'a str, Self)> {
        let parts: Vec<_> = path.rsplitn(3, '/').collect();
        let [id, repo, owner] = parts[..] else {
            return not_found("Learning not found".into());
        };
        let (id, store) = (number(id)?, store(app)?);
        let key = owner_key(store, owner, repo).await?;
        let learning = Self {
            store,
            key,
            repo,
            id,
        };
        Ok((owner, learning))
    }

    async fn load(&self) -> Checked<Value> {
        let query = self.store.pool.query_scalar::<Value>(sql!(
            "SELECT ",
            object,
            [
                learned!("state<>'off'"),
                learned!("json(CASE WHEN state<>'off' THEN 'true' ELSE 'false' END)")
            ],
            " FROM rules WHERE owner=$1 AND repo=$2 AND id=$3 AND state<>'deleted'"
        ));
        let query = query.bind(&self.key).bind(self.repo).bind(self.id);
        match read(query.fetch_optional()).await? {
            Some(row) => Ok(row),
            None => not_found("Learning not found".into()),
        }
    }

    /// Like Python, this succeeds if the learning is gone.
    async fn set(&self, on: bool) -> Result<()> {
        let query = self
            .store
            .pool
            .query(
                "UPDATE rules SET state=$4, updated_at=$5 \
                 WHERE owner=$1 AND repo=$2 AND id=$3 AND state<>'deleted'",
            )
            .bind(&self.key)
            .bind(self.repo)
            .bind(self.id)
            .bind(if on { "active" } else { "off" })
            .bind(now()?);
        read(query.execute()).await.map(|_| ())
    }
}

async fn learning(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(path): Path<String>,
) -> Reply {
    let (owner, learning) = Learning::at(&app, &path).await?;
    let mut row = learning.load().await?;
    if row["status"] != "approved" && !user.admin && row["created_by"] != user.name {
        let message = "Not allowed to view this learning".into();
        return Err(Failure(StatusCode::FORBIDDEN, "detail", message));
    }
    row["owner"] = json!(owner);
    row["repo"] = json!(learning.repo);
    Ok(Json(row).into_response())
}

fn other() -> String {
    "other".into()
}

#[derive(Deserialize)]
struct Learned {
    rule_text: String,
    #[serde(default = "other")]
    category: String,
    #[serde(default)]
    path_pattern: String,
    /// Not in Python.
    #[serde(default)]
    technologies: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Active {
    active: bool,
}

/// Approve or reject `owner/repo/id`.
async fn decide(app: &App, user: &User, path: &str, on: bool) -> Reply {
    admin(user)?;
    let (_, learning) = Learning::at(app, path).await?;
    learning.set(on).await?;
    done()
}

/// Write a learning for `owner/repo`, or decide on an existing one. Only the
/// former has a body.
async fn post_learning(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(path): Path<String>,
    body: Checked<Body<Learned>>,
) -> Reply {
    match path.rsplit_once('/') {
        Some((path, "approve")) if path.matches('/').count() > 1 => {
            return decide(&app, &user, path, true).await;
        }
        Some((path, "reject")) if path.matches('/').count() > 1 => {
            return decide(&app, &user, path, false).await;
        }
        _ => {}
    }
    let Body(body) = body?;
    if body.rule_text.trim().is_empty() {
        return Err(empty());
    }
    let Some((owner, repo)) = path.rsplit_once('/') else {
        return not_found(format!("Repo {path} not found"));
    };
    let store = store(&app)?;
    let key = owner_key(store, owner, repo).await?;
    let query = store
        .pool
        .query_scalar::<Value>(sql!(
            "INSERT INTO rules (owner, repo, content, category, path_pattern, state, created_by, \
         created_at, updated_at, technologies) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9) RETURNING ",
            object,
            [
                learned!("state<>'off'"),
                learned!("json(CASE WHEN state<>'off' THEN 'true' ELSE 'false' END)")
            ]
        ))
        .bind(key)
        .bind(repo)
        .bind(text(&body.rule_text))
        .bind(text(&body.category))
        .bind(text(&body.path_pattern))
        .bind(first_state(&user))
        .bind(&user.name)
        .bind(now()?)
        .bind(joined(&body.technologies)?);
    Ok(Json(read(query.fetch_one()).await?).into_response())
}

async fn switch_learning(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(path): Path<String>,
    Body(body): Body<Active>,
) -> Reply {
    let Some(path) = path.strip_suffix("/active") else {
        return Err(missing().await);
    };
    admin(&user)?;
    let (_, learning) = Learning::at(&app, path).await?;
    learning.set(body.active).await?;
    done()
}

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/rules", get(rules).post(create_rule))
        .route(
            "/api/rules/{id}",
            put(update_rule).patch(decide_rule).delete(delete_rule),
        )
        .route("/api/learned-rules", get(learnings))
        // GitLab owners can contain slashes, so the handlers split the path.
        .route(
            "/api/learned-rules/{*path}",
            get(learning).post(post_learning).patch(switch_learning),
        )
}
