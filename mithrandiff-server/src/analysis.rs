//! Looks for problems in the existing code of a repository, not only in what a pull
//! request changes. An admin starts it and picks the findings that become issues.
use crate::{
    Result, Shared,
    context::add_folder_rules,
    dashboard::{App, Failure, Reply, missing, store},
    dispatch::{Command, matching},
    fetch::{MIB, Snapshot},
    github::Token,
    indexing::Job,
    pages::{not_found, read},
    progress::Usage,
    settings::Settings,
    store::{Store, User, failed, now, stored_owner, text},
    tools::{Source, Tools},
};
use axum::{Json, http::StatusCode, response::IntoResponse};
use futures_util::{StreamExt, TryStreamExt, stream};
use mithrandiff_core::{
    index::Scope,
    review::{self, Comment, Config, Plan},
    scheduler::PullRequest,
    technology::Projects,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    num::NonZeroU64,
    pin::pin,
    sync::{Arc, atomic::Ordering::Relaxed},
};
use tokio::sync::watch;

/// Characters of code in one request. With more, models overlook more.
const BATCH: usize = 80_000;
/// Findings kept of each batch.
const FINDINGS: usize = 20;
/// Batches that may fail in a row before the model counts as unavailable.
const FAILURES: usize = 3;
/// Issues opened at once, as GitHub limits how fast one may write.
const ISSUES: usize = 50;
/// Findings closed at once.
const CLOSING: usize = 500;
const OPENING: &str = "opening";

const TASK: &str = "This is not a pull request. The diff shows whole files of the default branch \
    as added, to find problems in existing code. Somebody will open an issue for a finding and \
    fix it later, so only report real problems that are worth that. Do not say that this change \
    or pull request adds something.";

pub(crate) struct Request {
    repo: String,
    folder: String,
    installation: Option<u64>,
    /// Its row.
    id: i64,
}

/// The files to analyze with their sizes, and how many are too large.
struct Selected {
    files: BTreeMap<String, usize>,
    too_large: usize,
}

impl Selected {
    /// Whether this is the `AGENTS.md` of a folder with files to analyze.
    fn has_rules(&self, path: &str) -> bool {
        path.strip_suffix("AGENTS.md").is_some_and(|folder| {
            (folder.is_empty() || folder.ends_with('/'))
                && self.files.keys().any(|file| file.starts_with(folder))
        })
    }
}

fn select(all: &BTreeMap<String, usize>, scope: &Scope, folder: &str, limit: usize) -> Selected {
    let inside = |path: &str| {
        let rest = path.strip_prefix(folder);
        folder.is_empty() || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let (files, large): (BTreeMap<_, _>, BTreeMap<_, _>) = all
        .iter()
        .filter(|(path, _)| inside(path) && scope.contains(path))
        .map(|(path, size)| (path.clone(), *size))
        .partition(|(_, size)| *size <= limit);
    Selected {
        files,
        too_large: large.len(),
    }
}

fn limit(settings: &Settings) -> usize {
    match settings.index.max_file_size {
        0 => 64 * MIB,
        size => size,
    }
}

/// The latest commit and its files.
async fn listed(
    shared: &Shared,
    repo: &str,
    token: &Token,
) -> Result<(Snapshot, BTreeMap<String, usize>)> {
    let github = &shared.github;
    let branch = github.default_branch(repo, token).await?;
    let at = github.snapshot(repo, &branch, token).await?;
    let at = at.ok_or("the repository is empty")?;
    let files = github.sizes(repo, &at, token).await?;
    Ok((at, files))
}

/// A path in a diff. Like Git, quotes one with special characters.
fn quoted(path: &str) -> String {
    let special = |c: char| c.is_control() || c == '"' || c == '\\';
    if !path.contains(special) {
        return format!("b/{path}");
    }
    let escaped = path.chars().map(|c| match special(c) {
        true => c
            .to_string()
            .bytes()
            .map(|b| format!("\\{b:03o}"))
            .collect(),
        false => c.to_string(),
    });
    format!("\"b/{}\"", escaped.collect::<String>())
}

/// Files as a diff that adds them.
fn added<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut diff = String::new();
    for (path, content) in files {
        let lines = content.lines().count();
        if lines == 0 {
            continue;
        }
        diff += &format!(
            "--- /dev/null\n+++ {}\n@@ -0,0 +1,{lines} @@\n",
            quoted(path)
        );
        for line in content.lines() {
            diff += "+";
            diff += line;
            diff += "\n";
        }
    }
    diff
}

/// Neighbours share a batch, as they often belong together.
fn batches<'a>(files: &[(&'a str, &'a str)]) -> Vec<Vec<(&'a str, &'a str)>> {
    let mut batches: Vec<Vec<_>> = vec![];
    let mut size = 0;
    for &(path, content) in files {
        if batches.is_empty() || size + content.len() > BATCH {
            batches.push(vec![]);
            size = 0;
        }
        size += content.len();
        batches.last_mut().unwrap().push((path, content));
    }
    batches
}

/// The settings of reviews, without the limits that suit pull requests.
fn config(settings: &Settings, bot: &str, conventions: String) -> Config {
    let mut config = settings.config.clone();
    config.title = "Analysis of existing code".into();
    config.bot_name = bot.into();
    config.conventions = conventions;
    config.filter.max_files = usize::MAX;
    config.filter.max_comments = FINDINGS;
    config.review.max_diff_size = usize::MAX;
    config.review.max_file_size = usize::MAX;
    // The dashboard lists the packages with their vulnerabilities.
    config.review.dependency_overlap = false;
    config.review.osv_scan = false;
    config
}

pub(crate) async fn run(
    shared: Arc<Shared>,
    request: Request,
    job: Arc<Job>,
    mut alive: watch::Receiver<()>,
) {
    let (status, error) = tokio::select! {
        biased;
        _ = alive.changed() => ("interrupted", "The server stopped".into()),
        _ = job.stop.notified() => ("cancelled", String::new()),
        result = analyze(&shared, &request, &job) => match result {
            Ok(0) => ("completed", String::new()),
            Ok(files) => ("completed", format!("{files} files could not be analyzed")),
            Err(reason) => {
                eprintln!("Mithrandiff analysis of {} failed: {reason}", request.repo);
                ("failed", reason.into())
            }
        },
    };
    if let Some(store) = &shared.store
        && let Err(reason) = store.end_analysis(&request, status, &error).await
    {
        eprintln!(
            "Mithrandiff analysis of {} not saved: {reason}",
            request.repo
        );
    }
    job.finish(status, error);
}

/// Returns how many files could not be analyzed.
async fn analyze(shared: &Shared, request: &Request, job: &Job) -> Result<usize> {
    let store = shared.store.as_ref().ok_or("missing database")?;
    let repo = &*request.repo;
    let work = shared.board.add("analysis", repo, None);
    let waiting = work.usage.open("waiting");
    let turn = shared.analyzing.acquire().await;
    let _turn = turn.map_err(|_| "analysis stopped")?;
    drop(waiting);
    let _step = work.usage.open("analysis");
    let settings = shared.settings(repo).await;
    let scope = Scope::new(settings.excluded()?)?;
    let limit = limit(&settings);
    let token = shared.github.token(request.installation).await?;
    let (at, all) = listed(shared, repo, &token).await?;
    let selected = select(&all, &scope, &request.folder, limit);
    if selected.files.is_empty() {
        return Err("there are no files to analyze");
    }
    let total = selected.files.len();
    work.total.store(total, Relaxed);
    store.begin_analysis(request, &at.commit, &selected).await?;

    // The model may read all of them, but no excluded ones.
    let rules = |path: &str| selected.has_rules(path) && !scope.excludes(path);
    let readable = |path: &str| scope.contains(path) || rules(path);
    let wanted = all.keys().filter(|path| readable(path));
    let wanted: BTreeMap<_, _> = wanted.map(|path| (path.clone(), limit)).collect();
    let mut contents = shared.github.archive(repo, &at, wanted, &token).await?;
    // Archives leave out files marked `export-ignore`.
    for path in selected.files.keys() {
        if !contents.contains_key(path) {
            let file = shared.github.file(repo, &at.commit, path, limit, &token);
            contents.insert(path.clone(), file.await.unwrap_or_default());
        }
    }
    let contents: BTreeMap<String, String> = contents
        .into_iter()
        .filter_map(|(path, content)| Some((path, content?)))
        .collect();

    // Only its repository counts here.
    let pr = PullRequest {
        platform: store.platform,
        repo: repo.into(),
        number: NonZeroU64::MIN,
    };
    let rules = store.guidance(&pr).await?;
    let projects = Projects::find(all.keys().map(String::as_str));
    let config = config(&settings, &shared.bot, store.conventions(&pr).await?);
    let source = Source::Files(&contents);

    let files: Vec<_> = selected
        .files
        .keys()
        .filter_map(|path| Some((path.as_str(), contents.get(path)?.as_str())))
        .collect();
    let mut missed = total - files.len();
    let most = config.review.max_concurrent_chunks.max(1);
    // Together they count as one review, also when they share the slots with others.
    let model = settings.model.clone().together(most);
    let usage = Usage::default();
    let review = async |batch: Vec<(&str, &str)>| {
        let diff = added(batch.iter().copied());
        let mut plan = Plan::prepare(&diff, config.clone(), |s| s.chars().count() / 4)?;
        let own = matching(
            rules.clone(),
            &settings.technologies,
            &projects,
            false,
            plan.selected(),
        );
        plan.set_rules([TASK.into()].into_iter().chain(own).collect());
        add_folder_rules(&mut plan, &source).await;
        let tools = Tools::new(Source::Files(&contents), &config, &plan);
        let review = model.review(plan, tools.as_ref(), None, false, false, usage.clone());
        Result::Ok((batch.len(), review.await?.outcome))
    };
    let (mut done, mut number, mut failures) = (0, 0, 0);
    // Not in order, so that what is done gets saved, however the analysis ends.
    let reviews = stream::iter(batches(&files)).map(review);
    let mut reviews = pin!(reviews.buffer_unordered(most));
    while let Some((files, outcome)) = reviews.try_next().await? {
        done += files;
        if outcome.failed_chunks > 0 {
            missed += outcome.failed_paths.len();
            done -= outcome.failed_paths.len();
            failures += 1;
        } else {
            failures = 0;
        }
        store
            .save_findings(request, number, &outcome.comments, done, usage.tokens())
            .await?;
        number += outcome.comments.len();
        work.done.store(done, Relaxed);
        job.done.store(done, Relaxed);
        if failures == FAILURES {
            return Err("the model did not answer several times in a row");
        }
    }
    Ok(missed)
}

fn int(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

impl Store {
    /// How the tables of analyses name a repository.
    fn analyzed<'a>(&self, repo: &'a str) -> Result<(String, &'a str)> {
        let (owner, repo) = repo.rsplit_once('/').ok_or("invalid repository")?;
        Ok((stored_owner(self.platform, owner), repo))
    }

    async fn begin_analysis(&self, on: &Request, sha: &str, selected: &Selected) -> Result<()> {
        let (owner, repo) = self.analyzed(&on.repo)?;
        self.pool
            .query(
                "UPDATE analyses SET sha=$4, files=$5, too_large=$6 \
                 WHERE owner=$1 AND repo=$2 AND id=$3",
            )
            .bind(owner)
            .bind(repo)
            .bind(on.id)
            .bind(sha)
            .bind(int(selected.files.len()))
            .bind(int(selected.too_large))
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Keep what a batch found, so that a stopped analysis is not lost.
    async fn save_findings(
        &self,
        on: &Request,
        first: usize,
        found: &[Comment],
        done: usize,
        tokens: u64,
    ) -> Result<()> {
        let (owner, repo) = self.analyzed(&on.repo)?;
        let mut tx = self.pool.begin().await.map_err(failed)?;
        let known = tx
            .query(
                "UPDATE analyses SET done=$4, tokens=$5 WHERE owner=$1 AND repo=$2 AND id=$3 \
                 AND EXISTS (SELECT 1 FROM repos WHERE platform=$6 AND owner||'/'||repo=$7)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(on.id)
            .bind(int(done))
            .bind(i64::try_from(tokens).unwrap_or(i64::MAX))
            .bind(self.platform.as_str())
            .bind(&on.repo)
            .execute()
            .await
            .map_err(failed)?;
        if known == 0 {
            return Err("the repository was renamed or removed meanwhile");
        }
        for (index, comment) in found.iter().enumerate() {
            tx.query(
                "INSERT INTO analysis_findings (owner, repo, analysis, number, finding) \
                 VALUES ($1,$2,$3,$4,$5)",
            )
            .bind(&owner)
            .bind(repo)
            .bind(on.id)
            .bind(int(first + index))
            .bind(json!(comment).to_string())
            .execute()
            .await
            .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }

    async fn end_analysis(&self, on: &Request, status: &str, error: &str) -> Result<()> {
        let (owner, repo) = self.analyzed(&on.repo)?;
        self.pool
            .query(
                "UPDATE analyses SET status=$4, error=$5, finished_at=$6 \
                 WHERE owner=$1 AND repo=$2 AND id=$3",
            )
            .bind(owner)
            .bind(repo)
            .bind(on.id)
            .bind(status)
            .bind(text(error))
            .bind(millis()?)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Change the issue of a finding. False if it was not `from`, or is closed and has
    /// none. An issue tracks the finding from then on, even if it was closed meanwhile.
    async fn mark(&self, repo: &str, id: (i64, i64), from: &str, to: &str) -> Result<bool> {
        let (owner, repo) = self.analyzed(repo)?;
        let query = self.pool.query(
            "UPDATE analysis_findings SET issue=$6, \
             closed=CASE WHEN $6 LIKE 'http%' THEN '' ELSE closed END, \
             reason=CASE WHEN $6 LIKE 'http%' THEN '' ELSE reason END \
             WHERE owner=$1 AND repo=$2 AND analysis=$3 AND number=$4 AND issue=$5 \
             AND (issue<>'' OR closed='')",
        );
        let query = query.bind(owner).bind(repo).bind(id.0).bind(id.1);
        let changed = query.bind(from).bind(to).execute().await;
        Ok(changed.map_err(failed)? > 0)
    }

    /// Close or reopen findings. Returns how many, without those that do not exist or
    /// have an issue.
    async fn close(&self, repo: &str, on: &Closed, state: &str, reason: &str) -> Result<usize> {
        let (owner, repo) = self.analyzed(repo)?;
        let mut tx = self.pool.begin().await.map_err(failed)?;
        let mut changed = 0;
        for number in &on.findings {
            let query = tx.query(
                "UPDATE analysis_findings SET closed=$5, reason=$6 WHERE owner=$1 AND repo=$2 \
                 AND analysis=$3 AND number=$4 AND issue NOT LIKE 'http%'",
            );
            let query = query
                .bind(&owner)
                .bind(repo)
                .bind(on.analysis)
                .bind(*number);
            let done = query.bind(state).bind(text(reason)).execute().await;
            changed += usize::from(done.map_err(failed)? > 0);
        }
        tx.commit().await.map_err(failed)?;
        Ok(changed)
    }

    /// The installation that can read it, or None if it is not registered.
    async fn installation(&self, owner: &str, repo: &str) -> Result<Option<Option<u64>>> {
        let query = self
            .pool
            .query_scalar::<Option<i32>>(
                "SELECT installation_id FROM repos WHERE platform=$1 AND owner=$2 AND repo=$3",
            )
            .bind(self.platform.as_str())
            .bind(owner)
            .bind(repo);
        let found = query.fetch_optional().await.map_err(failed)?;
        let id = |id: Option<i32>| {
            id.and_then(|id| u64::try_from(id).ok())
                .filter(|id| *id > 0)
        };
        Ok(found.map(id))
    }
}

fn millis() -> Result<i64> {
    Ok((now()? * 1000.0) as i64)
}

fn refuse<T>(status: StatusCode, reason: impl Into<String>) -> std::result::Result<T, Failure> {
    Err(Failure(status, "detail", reason.into()))
}

fn folder(given: &str) -> String {
    given.trim().trim_matches('/').to_owned()
}

/// Whether this server may analyze it, and with which installation.
async fn allowed(app: &App, owner: &str, repo: &str) -> std::result::Result<Option<u64>, Failure> {
    // A read-only trial starts nothing.
    if !app.publish {
        return Err(missing().await);
    }
    match store(app)?.installation(owner, repo).await? {
        Some(installation) => Ok(installation),
        None => not_found(format!("Repo {owner}/{repo} not found")),
    }
}

/// What an analysis would read at least.
pub(crate) async fn estimate(app: &App, owner: &str, repo: &str, within: &str) -> Reply {
    let installation = allowed(app, owner, repo).await?;
    let name = format!("{owner}/{repo}");
    let settings = app.settings(&name).await;
    let scope = Scope::new(settings.excluded()?)?;
    let files = async {
        let token = app.github.token(installation).await?;
        listed(app, &name, &token).await
    };
    let (_, files) = match files.await {
        Ok(files) => files,
        Err(reason) => return refuse(StatusCode::BAD_GATEWAY, reason),
    };
    let found = select(&files, &scope, &folder(within), limit(&settings));
    let review = &settings.config.review;
    let passes = 1 + usize::from(review.security_pass) + usize::from(review.quality_pass);
    let tokens = found.files.values().sum::<usize>() / 4 * passes;
    let body = json!({"files":found.files.len(),"too_large":found.too_large,"tokens":tokens});
    Ok(Json(body).into_response())
}

#[derive(Deserialize)]
pub(crate) struct Start {
    #[serde(default)]
    folder: String,
}

pub(crate) async fn start(app: &App, user: &User, (owner, repo): (&str, &str), on: Start) -> Reply {
    let installation = allowed(app, owner, repo).await?;
    let name = format!("{owner}/{repo}");
    let Some(job) = app.analyses.start(&name)? else {
        return refuse(StatusCode::CONFLICT, "An analysis is already running");
    };
    let queue = async {
        let request = Request {
            folder: folder(&on.folder),
            installation,
            id: millis()?,
            repo: name.clone(),
        };
        let store = store(app)?;
        let (owner, repo) = store.analyzed(&name)?;
        let insert = store
            .pool
            .query(
                "INSERT INTO analyses (owner, repo, id, folder, status, created_by) \
                 VALUES ($1,$2,$3,$4,'running',$5)",
            )
            .bind(owner)
            .bind(repo)
            .bind(request.id)
            .bind(text(&request.folder))
            .bind(&user.name);
        read(insert.execute()).await?;
        let command = Command::Analyze(Box::new(request), job.clone());
        let sent = app.tx.send(command).await;
        sent.map_err(|_| Failure::from("server is stopping"))
    };
    if let Err(failure) = queue.await {
        job.finish("failed", "Could not start".into());
        return Err(failure);
    }
    Ok(Json(json!({"status":"running"})).into_response())
}

pub(crate) fn cancel(app: &App, owner: &str, repo: &str) -> Reply {
    let found = app.analyses.cancel(&format!("{owner}/{repo}"));
    let status = if found { "cancelling" } else { "not_running" };
    Ok(Json(json!({"status":status})).into_response())
}

/// Whether both seem to be about the same problem. The code may have moved, and the
/// model words it differently each time.
fn similar(a: &Value, b: &Value) -> bool {
    let line = |v: &Value| v["line"].as_u64().unwrap_or_default();
    a["path"] == b["path"]
        && (a["title"] == b["title"]
            || a["category"] == b["category"] && line(a).abs_diff(line(b)) <= 20)
}

fn sensitive(finding: &Value) -> bool {
    let said = |key: &str| finding[key].as_str().unwrap_or_default();
    // All that the issue would show.
    let text = ["title", "body", "suggestion"].map(said).join(" ");
    review::sensitive(said("category"), &text)
}

/// The last analysis with its findings, or null.
pub(crate) async fn last(app: &App, owner: &str, repo: &str) -> Reply {
    type Row = (
        i64,
        String,
        String,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        String,
        Option<i64>,
    );
    let store = store(app)?;
    let name = format!("{owner}/{repo}");
    let (key, repo) = store.analyzed(&name)?;
    // Before its row is read, as it may end in between.
    let running = app.analyses.running(&name);
    let query = store
        .pool
        .query_as::<Row>(
            "SELECT id, folder, sha, status, error, files, done, too_large, tokens, created_by, \
             finished_at FROM analyses WHERE owner=$1 AND repo=$2 ORDER BY id DESC LIMIT 1",
        )
        .bind(&key)
        .bind(repo);
    let Some(row) = read(query.fetch_optional()).await? else {
        return Ok(Json(Value::Null).into_response());
    };
    let (id, folder, sha, status, error, files, done, too_large, tokens, by, finished) = row;
    // A killed server could not say so.
    let lost = status == "running" && !running && !app.analyses.running(&name);
    let status = if lost { "interrupted" } else { &status };
    let query = store
        .pool
        .query_as::<(i64, i64, String, String, String, String)>(
            "SELECT analysis, number, finding, issue, closed, reason FROM analysis_findings \
             WHERE owner=$1 AND repo=$2 AND (analysis=$3 OR issue<>'') ORDER BY analysis, number",
        )
        .bind(&key)
        .bind(repo)
        .bind(id);
    let rows = read(query.fetch_all()).await?;
    let private = store.pool.query_scalar::<Option<bool>>(
        "SELECT private FROM repos WHERE platform=$1 AND owner=$2 AND repo=$3",
    );
    let private = private.bind(store.platform.as_str()).bind(owner).bind(repo);
    let private = read(private.fetch_optional()).await?.flatten() == Some(true);
    let rows = rows.into_iter().map(|row| {
        let (analysis, number, finding, issue, closed, reason) = row;
        let mut finding: Value = serde_json::from_str(&finding).unwrap_or_default();
        finding["closed"] = json!(closed);
        finding["reason"] = json!(reason);
        (analysis, number, finding, issue)
    });
    let (own, earlier): (Vec<_>, Vec<_>) = rows.partition(|row| row.0 == id);
    let findings = own.into_iter().map(|(_, number, mut finding, issue)| {
        let same = earlier
            .iter()
            .rev()
            .find(|(.., other, issue)| issue.starts_with("http") && similar(&finding, other));
        let same = same.filter(|_| issue.is_empty()).map(|row| &row.3);
        finding["number"] = json!(number);
        finding["issue"] = json!(issue);
        finding["similar"] = json!(same);
        // GitHub is asked again before an issue is opened.
        finding["blocked"] = json!(sensitive(&finding) && !private);
        finding
    });
    let findings: Vec<_> = findings.collect();
    Ok(Json(json!({
        "id":id,"folder":folder,"sha":sha,"status":status,"error":error,"files":files,
        "done":done,"too_large":too_large,"tokens":tokens,"created_by":by,"finished_at":finished,
        "findings":findings,
    }))
    .into_response())
}

#[derive(Deserialize)]
pub(crate) struct Chosen {
    analysis: i64,
    findings: Vec<i64>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Fixed,
    Dismissed,
    Open,
}

#[derive(Deserialize)]
pub(crate) struct Closed {
    analysis: i64,
    findings: Vec<i64>,
    state: State,
    #[serde(default)]
    reason: String,
}

/// Close these findings, or open them again.
pub(crate) async fn close(app: &App, owner: &str, repo: &str, on: Closed) -> Reply {
    let store = store(app)?;
    if store.installation(owner, repo).await?.is_none() {
        return not_found(format!("Repo {owner}/{repo} not found"));
    }
    if on.findings.is_empty() || on.findings.len() > CLOSING {
        let reason = format!("Choose from 1 to {CLOSING} findings");
        return refuse(StatusCode::BAD_REQUEST, reason);
    }
    let reason: String = on.reason.trim().chars().take(1000).collect();
    let (state, reason) = match on.state {
        State::Fixed => ("fixed", &*reason),
        State::Dismissed => ("dismissed", &*reason),
        State::Open => ("", ""),
    };
    let name = format!("{owner}/{repo}");
    let changed = store.close(&name, &on, state, reason).await?;
    let error = "Some findings do not exist or have an issue";
    let error = (changed < on.findings.len()).then_some(error);
    Ok(Json(json!({"changed":changed,"error":error})).into_response())
}

/// Open an issue for each of these findings.
pub(crate) async fn issues(app: &App, owner: &str, repo: &str, chosen: Chosen) -> Reply {
    let installation = allowed(app, owner, repo).await?;
    if chosen.findings.is_empty() || chosen.findings.len() > ISSUES {
        let reason = format!("Choose from 1 to {ISSUES} findings");
        return refuse(StatusCode::BAD_REQUEST, reason);
    }
    let (app, name) = (app.clone(), format!("{owner}/{repo}"));
    // Goes on if the browser does not wait, so that every issue is noted.
    let opened = tokio::spawn(async move { open(&app, &name, installation, chosen).await });
    let opened = opened.await.map_err(|_| "opening issues stopped")?;
    let (opened, error) = match opened {
        Ok(done) => done,
        Err(reason) => return refuse(StatusCode::BAD_GATEWAY, reason),
    };
    Ok(Json(json!({"opened":opened,"error":error})).into_response())
}

/// How many it opened, and why not all.
async fn open(
    app: &Shared,
    repo: &str,
    installation: Option<u64>,
    chosen: Chosen,
) -> Result<(usize, Option<&'static str>)> {
    let store = app.store.as_ref().ok_or("missing database")?;
    let (owner, name) = store.analyzed(repo)?;
    let token = app.github.token(installation).await?;
    let home = app.github.home(repo, &token).await?;
    if !home.has_issues {
        return Ok((0, Some("Issues are turned off in this repository")));
    }
    let (mut opened, mut skipped) = (0, None);
    for number in chosen.findings {
        let query = store
            .pool
            .query_as::<(String, String, String)>(
                "SELECT f.finding, a.sha, f.closed FROM analysis_findings f JOIN analyses a \
                 ON a.owner=f.owner AND a.repo=f.repo AND a.id=f.analysis \
                 WHERE f.owner=$1 AND f.repo=$2 AND f.analysis=$3 AND f.number=$4",
            )
            .bind(&owner)
            .bind(name)
            .bind(chosen.analysis)
            .bind(number);
        let Some((finding, sha, closed)) = query.fetch_optional().await.map_err(failed)? else {
            skipped = Some("A finding no longer exists");
            continue;
        };
        if !closed.is_empty() {
            skipped = Some("Closed findings get no issue");
            continue;
        }
        let finding: Value = serde_json::from_str(&finding).map_err(|_| "damaged finding")?;
        // Anyone could read about it before it is fixed.
        if sensitive(&finding) && !home.private {
            skipped = Some("Security findings of a public repository stay in the dashboard");
            continue;
        }
        let id = (chosen.analysis, number);
        // Whoever marks it first opens it.
        if !store.mark(repo, id, "", OPENING).await? {
            continue;
        }
        let link = app.github.link(&home, &sha, &finding);
        let title = finding["title"].as_str().unwrap_or("Finding");
        match app
            .github
            .open_issue(repo, title, &body(&finding, &link), &token)
            .await
        {
            Ok(url) => {
                store.mark(repo, id, OPENING, &url).await?;
                opened += 1;
            }
            Err((reason, sent)) => {
                // Without an answer the issue may exist, so do not offer it again.
                if !sent {
                    store.mark(repo, id, OPENING, "").await?;
                }
                return Ok((opened, Some(reason)));
            }
        }
    }
    Ok((opened, skipped))
}

fn body(finding: &Value, link: &str) -> String {
    let said = |key: &str| finding[key].as_str().unwrap_or_default();
    let mut body = format!("{}\n\n{link}\n", said("body"));
    let suggestion = said("suggestion");
    if !suggestion.is_empty() {
        // Longer than any fence in it.
        let longest = suggestion.split(|c| c != '`').map(str::len).max();
        let fence = "`".repeat(longest.unwrap_or_default().max(2) + 1);
        body += &format!(
            "\nPossible fix:\n\n{fence}\n{}\n{fence}\n",
            suggestion.trim_end()
        );
    }
    // GitHub takes up to 65,536 characters.
    let body: String = body.chars().take(60_000).collect();
    let kind = format!("{}, {}", said("severity"), said("category"));
    format!("{body}\n---\nFound by Mithrandiff in an analysis of the repository ({kind}).")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_files_make_a_diff() {
        let odd = "a\\b/\"é\t\u{85}\n.rs";
        let files = [
            ("a b/x.rs", "one\r\n--- two\n\nthree"),
            ("empty.rs", ""),
            (odd, "x"),
        ];
        let diff = added(files);
        let plan = Plan::prepare(&diff, Config::default(), |s| s.len()).unwrap();
        assert_eq!(plan.selected(), ["a b/x.rs", odd]);
        assert!(
            plan.patch("a b/x.rs")
                .ends_with("+one\n+--- two\n+\n+three\n")
        );
    }

    #[test]
    fn files_are_selected_and_split() {
        let sizes = [
            "src/a.rs",
            "src/b.rs",
            "src2/c.rs",
            "src/logo.png",
            "src/old/d.rs",
        ];
        let sizes = sizes.map(|path| (path.to_owned(), if path == "src/b.rs" { 9 } else { 1 }));
        let scope = Scope::new(&["src/old/*".into()]).unwrap();
        let found = select(&sizes.into(), &scope, "src", 5);
        assert_eq!(found.files.keys().collect::<Vec<_>>(), ["src/a.rs"]);
        assert_eq!(found.too_large, 1);
        assert!(found.has_rules("AGENTS.md") && found.has_rules("src/AGENTS.md"));
        for path in ["src/old/AGENTS.md", "src2/AGENTS.md", "src/MY-AGENTS.md"] {
            assert!(!found.has_rules(path), "{path}");
        }

        let (large, small) = ("x".repeat(BATCH + 1), "x".repeat(BATCH / 2));
        let files = [("1", &*small), ("2", &small), ("3", &large), ("4", &small)];
        let sizes: Vec<_> = batches(&files).iter().map(Vec::len).collect();
        assert_eq!(sizes, [2, 1, 1]);
    }

    #[test]
    fn attacks_are_sensitive_whatever_the_category() {
        let found = |category: &str, key: &str, text: &str| {
            sensitive(&json!({"category":category,key:text}))
        };
        assert!(found(" Security", "title", "x"));
        assert!(found("bug", "title", "Hardcoded API key"));
        assert!(found("bug", "body", "Allows SQL injection"));
        assert!(found("bug", "suggestion", "// Prevents SQL injection"));
        assert!(!found("bug", "body", "Panics on empty input"));
    }

    #[test]
    fn the_same_problem_is_recognised() {
        let found = |path: &str, line: u64, category: &str, title: &str| json!({"path":path,"line":line,"category":category,"title":title});
        let known = found("a.rs", 50, "bug", "Panics");
        assert!(similar(&known, &found("a.rs", 60, "bug", "May panic")));
        assert!(similar(&known, &found("a.rs", 500, "clarity", "Panics")));
        assert!(!similar(&known, &found("a.rs", 90, "bug", "Leaks")));
        assert!(!similar(&known, &found("b.rs", 50, "bug", "Panics")));
    }
}
