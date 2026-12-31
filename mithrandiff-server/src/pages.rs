//! The dashboard's read-only pages: repositories, reviews, activity and
//! statistics. They only show repositories in the registry, like Python.
use crate::db::sql;
use crate::{
    Result, analysis,
    dashboard::{App, Failure, Reply, missing, store},
    links, rules,
    store::{Store, User, failed, now},
};
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::get,
};
use mithrandiff_core::review::is_lockfile;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};
use tokio::sync::Semaphore;

/// Leaves half of the database connections to webhooks and reviews.
static READING: Semaphore = Semaphore::const_new(2);

const DAY: f64 = 86400.0;

/// What of a review is shown. `outcome_json` also holds private diagnostics.
const REVIEW: [&str; 14] = [
    "id",
    "pr_number",
    "pr_title",
    "pr_url",
    "comments_posted",
    "blockers",
    "warnings",
    "suggestions",
    "files_reviewed",
    "lines_changed",
    "tokens_used",
    "duration_ms",
    "categories",
    "created_at",
];

/// The owner that rows of a repository are stored under. Only GitHub's is as is.
macro_rules! stored_owner {
    () => {
        "CASE platform WHEN 'github' THEN owner ELSE '_' || platform || '/' || owner END"
    };
}
pub(crate) use stored_owner;

macro_rules! event {
    ($prefix:literal) => {
        concat!("('owner', ", $prefix, ".owner, 'repo', ", $prefix, ".repo, ",
        "'id', e.id, 'pr_number', e.pr_number, 'pr_title', e.pr_title, 'pr_url', e.pr_url,
        'author', e.author, 'author_avatar_url', e.author_avatar_url, 'categories', e.categories,
        'comments_posted', e.comments_posted, 'blockers', e.blockers, 'warnings', e.warnings,
        'suggestions', e.suggestions, 'files_reviewed', e.files_reviewed, 'lines_changed', e.lines_changed,
        'tokens_used', e.tokens_used, 'duration_ms', e.duration_ms, 'created_at', e.created_at,
        'outcome_json', e.outcome_json, 'reviewed_paths', e.reviewed_paths)")
    }
}

/// Every review `e` of a registered repository `r`.
macro_rules! reviews {
    () => {
        concat!(
            "FROM (SELECT owner, repo, ",
            stored_owner!(),
            " AS stored FROM repos) r JOIN review_events e ON e.owner=r.stored AND e.repo=r.repo "
        )
    };
}

/// The last failed run of each pull request without any review, as a review that
/// found nothing. Otherwise nobody would see why it failed.
const FAILED: crate::db::Sql = sql!(
    "SELECT event FROM (SELECT row_number() OVER (PARTITION BY r.owner, r.repo, w.pr_number ORDER BY w.created_at DESC, w.id DESC) AS position, ",
    object,
    "(\
     'id', -w.id, 'owner', r.owner, 'repo', r.repo, 'pr_number', w.pr_number, \
     'pr_title', coalesce(p.title, ''), 'pr_url', coalesce(p.url, ''), \
     'author', coalesce(p.author, ''), 'author_avatar_url', '', 'categories', '', \
     'comments_posted', 0, 'blockers', 0, 'warnings', 0, 'suggestions', 0, \
     'files_reviewed', 0, 'lines_changed', 0, 'tokens_used', 0, \
     'duration_ms', w.duration_ms, 'created_at', w.created_at, 'outcome_json', \
     '{\"version\":1,\"drafted\":null,\"retained\":0,\"delivered\":0,\"failed\":0,\"unknown\":0,\
     \"status\":\"not_attempted\",\"coverage\":\"failed\",\"delivery_error\":false}') AS event \
     FROM (SELECT owner, repo, ",
    stored_owner!(),
    " AS stored FROM repos) r JOIN review_runs w ON w.owner=r.stored AND w.repo=r.repo \
     LEFT JOIN pull_requests p ON p.owner=w.owner AND p.repo=w.repo AND p.number=w.pr_number \
     WHERE w.status='failed' AND NOT EXISTS (SELECT 1 FROM review_events e \
     WHERE e.owner=w.owner AND e.repo=w.repo AND e.pr_number=w.pr_number) \
     AND ($1 = '' OR concat(r.owner, '/', r.repo) = $1) \
      ) ranked WHERE position=1"
);

/// Totals per period, whose format is $1.
const TOTALS: &str = concat!(
    "WITH e AS (SELECT to_char(to_timestamp(created_at) AT TIME ZONE 'UTC', $1) AS date, e.* ",
    reviews!(),
    "WHERE $2::float8 IS NULL OR created_at >= $2), \
     c AS (SELECT date, btrim(name) AS name, count(*) AS n \
      FROM e, unnest(string_to_array(categories, ',')) name WHERE btrim(name) <> '' GROUP BY 1, 2) \
     SELECT jsonb_build_object('date', date, 'reviews', count(*), 'comments', sum(comments_posted), \
     'blockers', sum(blockers), 'warnings', sum(warnings), 'suggestions', sum(suggestions), \
     'lines_changed', sum(lines_changed), 'tokens_used', sum(tokens_used), \
     'files_reviewed', sum(files_reviewed), 'duration_ms', sum(duration_ms::bigint), 'categories', \
     coalesce((SELECT jsonb_object_agg(name, n) FROM c WHERE c.date = e.date), '{}')) \
     FROM e GROUP BY date ORDER BY date COLLATE \"C\""
);

pub(crate) async fn read<T>(query: impl Future<Output = sqlx::Result<T>>) -> Result<T> {
    let query = async {
        let _permit = READING.acquire().await;
        query.await
    };
    tokio::time::timeout(Duration::from_secs(20), query)
        .await
        .map_err(|_| "database timed out")?
        .map_err(failed)
}

/// Rounds to this many decimals the way Python does.
pub(crate) fn rounded(n: f64, decimals: usize) -> f64 {
    format!("{n:.decimals$}").parse().unwrap_or_default()
}

pub(crate) fn not_found<T>(what: String) -> std::result::Result<T, Failure> {
    Err(Failure(StatusCode::NOT_FOUND, "detail", what))
}

/// What was delivered, or null if the stored text does not prove it.
fn outcome(stored: &str) -> Option<Value> {
    let data: Value = serde_json::from_str(stored).ok()?;
    let count = |key| data.get(key)?.as_u64();
    let (retained, delivered) = (count("retained")?, count("delivered")?);
    let (failed, unknown) = (count("failed")?, count("unknown")?);
    let drafted = data.get("drafted")?;
    let status = data["status"].as_str()?;
    let expected = match (delivered, unknown) {
        (d, _) if d == retained => "complete",
        (1.., _) => "partial",
        (0, 1..) => "unknown",
        (0, 0) => "failed",
    };
    let consistent = if status == "not_attempted" {
        delivered == 0 && failed == 0 && unknown == 0
    } else {
        delivered.checked_add(failed)?.checked_add(unknown)? == retained && status == expected
    };
    let valid = data["version"].as_u64() == Some(1)
        && consistent
        && (drafted.is_null() || drafted.as_u64()? >= retained)
        && matches!(
            data["coverage"].as_str()?,
            "complete" | "incomplete" | "failed" | "skipped"
        );
    let error = data["delivery_error"].as_bool()?;
    valid.then(|| {
        json!({"drafted":drafted,"retained":retained,"delivered":delivered,"failed":failed,
            "unknown":unknown,"status":status,"coverage":data["coverage"],"delivery_error":error})
    })
}

fn review(row: &Value) -> Map<String, Value> {
    let mut shown: Map<_, _> = REVIEW
        .iter()
        .map(|&key| (key.into(), row[key].clone()))
        .collect();
    let outcome = outcome(row["outcome_json"].as_str().unwrap_or_default());
    shown.insert("outcome".into(), outcome.into());
    shown
}

/// Null if the stored text is damaged.
fn parsed(stored: &str) -> Value {
    serde_json::from_str(stored).unwrap_or_default()
}

/// A branch policy, or nothing if it is unset or damaged.
pub(crate) fn policy(data: &Value) -> Option<Value> {
    let mode = data["mode"].as_str()?;
    let branches = match mode {
        "override" => data["branches"]
            .as_array()?
            .iter()
            .map(|b| b.as_str().map(str::trim).filter(|b| !b.is_empty()))
            .collect::<Option<Vec<_>>>()?,
        "inherit" | "disable" => vec![],
        _ => return None,
    };
    Some(json!({"mode":mode,"branches":branches}))
}

async fn repos(State(app): State<App>) -> Reply {
    let query = store(&app)?.pool.query_scalar::<Value>(sql!(
        "SELECT ",
        object,
        "('owner', owner, 'repo', repo, 'platform', platform, \
         'status', status, 'index_mode', index_mode, 'file_count', files_indexed, \
         'file_count_estimate', file_count_estimate, 'installation_id', installation_id, \
         'error', error, 'last_indexed', \
         ",
        indexed_at,
        ") \
         FROM repos ORDER BY owner, repo"
    ));
    Ok(Json(read(query.fetch_all()).await?).into_response())
}

/// Picks one platform, as the same name can exist on several.
macro_rules! preferred {
    () => {
        " ORDER BY platform=$3 DESC, CASE platform WHEN 'github' THEN 1 \
         WHEN 'gitlab' THEN 2 WHEN 'forgejo' THEN 3 WHEN 'bitbucket' THEN 4 ELSE 5 END LIMIT 1"
    };
}
pub(crate) use preferred;

/// The storage owner, branch policy and last indexing of a repository.
pub(crate) type Registered = (String, String, Option<String>);

pub(crate) async fn registered(
    store: &Store,
    owner: &str,
    repo: &str,
) -> Result<Option<Registered>> {
    let query = store.pool.query_as(sql!(
        "SELECT ",
        stored_owner!(),
        ", base_branch_policy, \
         ",
        indexed_at,
        " \
         FROM repos WHERE owner=$1 AND repo=$2",
        preferred!()
    ));
    read(
        query
            .bind(owner)
            .bind(repo)
            .bind(store.platform.as_str())
            .fetch_optional(),
    )
    .await
}

#[derive(Deserialize)]
struct Page {
    limit: Option<i64>,
    pr_number: Option<i32>,
    failures_only: Option<bool>,
    changed_paths: Option<String>,
    folder: Option<String>,
}

/// Owner, repository and view. GitLab owners can contain slashes, so this
/// cannot be a route.
fn split(path: &str) -> Option<(&str, &str, &str)> {
    let (rest, last) = path.rsplit_once('/')?;
    let view = matches!(
        last,
        "reviews"
            | "packages"
            | "vulnerabilities"
            | "branch-policy"
            | "scope"
            | "analysis"
            | "analysis-estimate"
            | "review-logs"
            | "review-findings"
            | "blast-radius"
            // Not served here.
            | "context"
            | "rules"
            | "blast-radius.svg"
            | "dependencies"
            | "external-refs"
            | "files"
            | "learned-rules"
    );
    match rest.rsplit_once('/') {
        Some((owner, repo)) if view => Some((owner, repo, last)),
        _ => Some((rest, last, "")),
    }
}

/// Why parts of a review failed. Anything else that is stored stays private.
#[derive(Deserialize, Serialize)]
struct Diagnostics {
    review_model: String,
    fallback_model: Option<String>,
    api_style: String,
    total_chunks: i64,
    failure_count: i64,
    failures: Vec<FailedChunk>,
}

#[derive(Deserialize, Serialize)]
struct FailedChunk {
    stage: Stage,
    chunk: i64,
    paths: Vec<String>,
    reason: String,
    hops: Option<i64>,
    diagnostics: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Review,
    Security,
    Dependency,
}

/// Reviews for diagnosis, from the last 200 or from one pull request.
async fn review_logs(
    store: &Store,
    key: &str,
    repo: &str,
    page: &Page,
) -> std::result::Result<Vec<Value>, Failure> {
    let limit = page.limit.unwrap_or(10);
    if !(1..=50).contains(&limit) || page.pr_number.is_some_and(|n| n < 1) {
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        return Err(Failure(status, "detail", "Invalid limit or number".into()));
    }
    let query = store
        .pool
        .query_as::<(Value, String)>(sql!(
            "SELECT ",
            object,
            "('review_id', id, 'pr_number', pr_number, \
         'created_at', created_at, 'duration_ms', duration_ms, 'tokens_used', tokens_used, 'steps', ",
            // Reviews by Python have none.
            ["(SELECT steps", "json((SELECT steps"],
            " FROM review_runs w WHERE w.owner=e.owner AND w.repo=e.repo \
             AND w.pr_number=e.pr_number AND w.review_id=e.id ORDER BY w.id LIMIT 1)",
            ["", ")"],
            "), outcome_json FROM review_events e WHERE owner=$1 AND repo=$2 \
         AND (CAST($3 AS INT) IS NULL OR pr_number=$3) ORDER BY created_at DESC, id \
         LIMIT CASE WHEN CAST($3 AS INT) IS NULL THEN 200 ELSE 2147483647 END"
        ))
        .bind(key)
        .bind(repo)
        .bind(page.pr_number);
    let mut logs = vec![];
    for (mut log, stored) in read(query.fetch_all()).await? {
        let outcome = outcome(&stored);
        let diagnostics = serde_json::from_value(parsed(&stored)["diagnostics"].clone());
        let diagnostics: Option<Diagnostics> = diagnostics.ok();
        let failed = diagnostics.as_ref().is_some_and(|d| d.failure_count != 0)
            || outcome.as_ref().is_some_and(|o| {
                matches!(o["coverage"].as_str(), Some("incomplete" | "failed"))
                    || o["delivery_error"] == true
                    || o["failed"] != 0
                    || o["unknown"] != 0
            });
        if failed || page.failures_only == Some(false) {
            log["outcome"] = outcome.into();
            log["diagnostics"] = json!(diagnostics);
            logs.push(log);
        }
    }
    logs.truncate(usize::try_from(limit).unwrap_or_default());
    Ok(logs)
}

/// What the latest reviews found, posted or not, and what became of it.
async fn findings(
    store: &Store,
    key: &str,
    repo: &str,
    page: &Page,
) -> std::result::Result<Vec<Value>, Failure> {
    let limit = page.limit.unwrap_or(20);
    if !(1..=200).contains(&limit) {
        let status = StatusCode::UNPROCESSABLE_ENTITY;
        return Err(Failure(status, "detail", "Invalid limit".into()));
    }
    let reviews = store
        .pool
        .query_as::<(i32, i32, f64, String, Option<Value>)>(sql!(
            "SELECT id, pr_number, created_at, outcome_json, (SELECT dropped FROM review_runs w \
             WHERE w.owner=e.owner AND w.repo=e.repo AND w.pr_number=e.pr_number \
             AND w.review_id=e.id ORDER BY w.id LIMIT 1) \
             FROM review_events e WHERE owner=$1 AND repo=$2 ORDER BY id DESC LIMIT $3"
        ))
        .bind(key)
        .bind(repo)
        .bind(limit);
    let reviews = read(reviews.fetch_all()).await?;
    let oldest = reviews.last().map_or(0, |review| review.0);
    let posted = store
        .pool
        .query_as::<(i32, Value)>(sql!(
            "SELECT review_id, ",
            object,
            "('path', path, 'line', line, 'severity', CASE severity WHEN '4' THEN 'blocker' \
             WHEN '3' THEN 'warning' WHEN '2' THEN 'suggestion' ELSE 'nitpick' END, \
             'category', category, 'title', title, 'details', ",
            ["details", "json(details)"],
            // A later review can raise a rejected finding again, so prefer that.
            ", 'outcome', (SELECT max(signal) FROM feedback_events f WHERE f.owner=c.owner \
             AND f.repo=c.repo AND f.pr_number=c.pr_number AND f.comment_path=c.path \
             AND f.comment_title=c.title AND f.signal IN ('accepted','rejected'))) \
             FROM review_comments c WHERE owner=$1 AND repo=$2 AND review_id>=$3 ORDER BY id"
        ))
        .bind(key)
        .bind(repo)
        .bind(oldest);
    let mut by_review: HashMap<i32, Vec<Value>> = HashMap::new();
    for (review, mut finding) in read(posted.fetch_all()).await? {
        // Empty for reviews from before this was kept.
        let details = finding["details"].take();
        for name in ["confidence", "found_by", "second_look", "self_check"] {
            finding[name] = details[name].clone();
        }
        finding["posted"] = json!(true);
        by_review.entry(review).or_default().push(finding);
    }
    let mut found = vec![];
    for (id, number, at, outcome, dropped) in reviews {
        let follow_up = parsed(&outcome)["follow_up"].clone();
        let mut all = by_review.remove(&id).unwrap_or_default();
        if let Some(Value::Array(dropped)) = dropped {
            all.extend(dropped.into_iter().map(|mut finding| {
                finding["posted"] = json!(false);
                finding["outcome"] = Value::Null;
                finding
            }));
        }
        for mut finding in all {
            if let Some(finding) = finding.as_object_mut() {
                finding.retain(|name, _| !matches!(&**name, "details" | "body"));
                finding.insert("review_id".into(), json!(id));
                finding.insert("pr_number".into(), json!(number));
                finding.insert("created_at".into(), json!(at));
                finding.insert("follow_up".into(), follow_up.clone());
            }
            found.push(finding);
        }
    }
    Ok(found)
}

async fn repo(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(path): Path<String>,
    Query(page): Query<Page>,
) -> Reply {
    let Some((owner, repo, view)) = split(&path) else {
        return not_found(format!("Repo {path} not found"));
    };
    if matches!(view, "review-logs" | "analysis" | "analysis-estimate") {
        rules::admin(&user)?;
    }
    let store = store(&app)?;
    let found = registered(store, owner, repo).await?;
    if view == "branch-policy" {
        let policy = found.and_then(|(_, stored, _)| policy(&parsed(&stored)));
        let policy = policy.unwrap_or_else(|| json!({"mode":"inherit","branches":[]}));
        return Ok(Json(policy).into_response());
    }
    let Some((key, branches, indexed)) = found else {
        return not_found(format!("Repo {owner}/{repo} not found"));
    };
    if view == "scope" {
        return rules::scope(&app, &user, owner, repo).await;
    }
    if view == "analysis" {
        return analysis::last(&app, owner, repo).await;
    }
    if view == "analysis-estimate" {
        let folder = page.folder.unwrap_or_default();
        return analysis::estimate(&app, owner, repo, &folder).await;
    }
    let rows = match view {
        "" => {
            let (files, refs) = files(store, &key, repo).await?;
            let count = |key: &str| -> usize {
                let sizes = files.iter().filter_map(|f| f[key].as_array());
                sizes.map(Vec::len).sum()
            };
            let lines: u64 = files.iter().filter_map(|f| f["loc"].as_u64()).sum();
            let body = json!({"owner":owner,"repo":repo,"file_count":files.len(),
                "symbols_count":count("symbols"),"imports_count":count("imports"),
                "external_refs_count":refs,"lines_count":lines,"last_indexed":indexed,
                "base_branch_policy":policy(&parsed(&branches)),"files":files});
            return Ok(Json(body).into_response());
        }
        "reviews" => {
            let query = store
                .pool
                .query_scalar::<Value>(sql!(
                    "SELECT ",
                    object,
                    event!("e"),
                    " FROM review_events e WHERE owner=$1 AND repo=$2 \
                 ORDER BY created_at DESC, id LIMIT $3"
                ))
                .bind(&key)
                .bind(repo)
                .bind(page.limit.unwrap_or(50).clamp(0, 1000));
            let rows = read(query.fetch_all()).await?;
            rows.iter().map(|row| review(row).into()).collect()
        }
        "review-logs" => review_logs(store, &key, repo, &page).await?,
        "review-findings" => findings(store, &key, repo, &page).await?,
        "packages" => packages(store, &key, repo).await?,
        "vulnerabilities" => {
            let query = store.pool.query_scalar(sql!(
                "SELECT ",
                object,
                "('package_name', package_name, 'ecosystem', ecosystem, \
                 'package_version', package_version, 'cve_id', cve_id, 'summary', summary, \
                 'severity', severity, 'advisory_url', advisory_url, 'fixed_in', fixed_in, \
                 'last_seen_at', last_seen_at) FROM vulnerabilities WHERE owner=$1 AND repo=$2 \
                 ORDER BY CASE severity WHEN 'critical' THEN 1 WHEN 'high' THEN 2
                 WHEN 'moderate' THEN 3 WHEN 'low' THEN 4 ELSE 5 END, LOWER(package_name), id"
            ));
            read(query.bind(&key).bind(repo).fetch_all()).await?
        }
        // No page asks about certain files.
        "blast-radius" if page.changed_paths.is_none() => {
            let found = links::blast_radius(store, &key, owner, repo).await?;
            return Ok(Json(found).into_response());
        }
        _ => return Err(missing().await),
    };
    Ok(Json(rows).into_response())
}

/// Indexed files and how many references they hold to other repositories.
async fn files(store: &Store, owner: &str, repo: &str) -> Result<(Vec<Value>, i64)> {
    let files = store.pool.query_scalar(sql!(
        "SELECT ",
        object,
        "('path', path, 'language', language, 'summary', summary, \
         'loc', loc, 'symbols', coalesce((SELECT ",
        ["jsonb_agg", "json_group_array"],
        "(",
        object,
        "('name', name, \
         'kind', kind, 'signature', signature)) FROM symbols s \
         WHERE s.owner=$1 AND s.repo=$2 AND s.file_path=f.path), '[]'), \
         'imports', coalesce((SELECT ",
        ["jsonb_agg", "json_group_array"],
        "(target_path) FROM imports i \
         WHERE i.owner=$1 AND i.repo=$2 AND i.source_path=f.path), '[]')) \
         FROM files f WHERE owner=$1 AND repo=$2 ORDER BY path",
        [" COLLATE \"C\"", ""]
    ));
    let refs = store.pool.query_scalar(
        "SELECT count(*) FROM external_refs x JOIN files f \
         ON f.owner=x.owner AND f.repo=x.repo AND f.path=x.file_path \
         WHERE x.owner=$1 AND x.repo=$2",
    );
    Ok((
        read(files.bind(owner).bind(repo).fetch_all()).await?,
        read(refs.bind(owner).bind(repo).fetch_one()).await?,
    ))
}

/// ID, name, kind, version, file and whether it is only for development.
type Row = (i32, String, String, String, String, bool);

/// One entry per package, with each version and the files that ask for it.
async fn packages(store: &Store, owner: &str, repo: &str) -> Result<Vec<Value>> {
    let query = store.pool.query_as::<Row>(
        "SELECT id, name, kind, version, file_path, is_dev <> 0 FROM package_manifests \
         WHERE owner=$1 AND repo=$2 ORDER BY LOWER(name), id",
    );
    let rows = read(query.bind(owner).bind(repo).fetch_all()).await?;
    type Versions = BTreeMap<String, BTreeSet<(String, String, bool)>>;
    let mut found: BTreeMap<(String, String), (Row, Versions)> = BTreeMap::new();
    for row in rows {
        let (id, name, kind, version, path, dev) = &row;
        let (shown, versions) = found
            .entry((kind.clone(), name.to_lowercase()))
            .or_insert_with(|| (row.clone(), Versions::new()));
        versions
            .entry(version.clone())
            .or_default()
            .insert((path.clone(), name.clone(), *dev));
        // Lockfiles hold the resolved version. Of several in one npm lockfile,
        // the last one counts.
        if is_lockfile(path) && !is_lockfile(&shown.4)
            || kind == "npm" && *name == shown.1 && *path == shown.4 && *id > shown.0
        {
            *shown = row;
        }
    }
    let entries = found.into_values().map(|(shown, versions)| {
        let (_, name, kind, version, path, dev) = shown;
        let mut versions: Vec<_> = versions.into_iter().collect();
        versions.sort_by_key(|(v, _)| *v != version);
        let versions: Vec<_> = versions
            .into_iter()
            .map(|(version, sources)| {
                let sources: Vec<_> = sources
                    .into_iter()
                    .map(|(path, name, dev)| json!({"name":name,"file_path":path,"is_dev":dev}))
                    .collect();
                json!({"version":version,"sources":sources})
            })
            .collect();
        json!({"name":name,"kind":kind,"version":version,"file_path":path,"is_dev":dev,
            "versions":versions})
    });
    Ok(entries.collect())
}

#[derive(Deserialize)]
struct Search {
    limit: Option<usize>,
    #[serde(default)]
    repo: String,
    #[serde(default)]
    q: String,
}

async fn activity(State(app): State<App>, Query(search): Query<Search>) -> Reply {
    let pool = &store(&app)?.pool;
    let limit = search.limit.unwrap_or(200).min(1000);
    let words = search.q.to_lowercase();
    let words: Vec<_> = words.split_whitespace().collect();
    // shortcut: a search reads every title, because `lower` in SQL depends on
    // the database's locale. Add a search column if histories get huge.
    let query = pool.query_as::<(i32, String)>(concat!(
        "SELECT e.id, concat(pr_title, ' #', pr_number, ' ', r.owner, '/', r.repo, ' ', categories) ",
        reviews!(),
        "WHERE $1 = '' OR concat(r.owner, '/', r.repo) = $1 \
         ORDER BY created_at DESC, e.id LIMIT $2"
    ))
    .bind(&search.repo)
    .bind(if words.is_empty() {limit as i64} else {i64::MAX});
    let ids: Vec<i32> = read(query.fetch_all())
        .await?
        .into_iter()
        .filter(|(_, text)| {
            let text = text.to_lowercase();
            words.iter().all(|word| text.contains(word))
        })
        .map(|(id, _)| id)
        .take(limit)
        .collect();
    let query = pool
        .query_scalar::<Value>(sql!(
            "SELECT ",
            object, event!("r"),
            " ",
            reviews!(),
            "WHERE e.id", [list "$1"], " ORDER BY created_at DESC, e.id"
        ))
        .array(ids);
    let mut rows = read(query.fetch_all()).await?;
    let failed = read(pool.query_scalar(FAILED).bind(&search.repo).fetch_all()).await?;
    rows.extend(failed.into_iter().filter(|row: &Value| {
        let text = |key: &str| row[key].as_str().unwrap_or_default();
        let (title, owner, repo) = (text("pr_title"), text("owner"), text("repo"));
        let text = format!("{title} #{} {owner}/{repo}", row["pr_number"]).to_lowercase();
        words.iter().all(|word| text.contains(word))
    }));
    let created = |row: &Value| row["created_at"].as_f64().unwrap_or_default();
    rows.sort_by(|a, b| created(b).total_cmp(&created(a)));
    rows.truncate(limit);
    let events: Vec<_> = rows
        .iter()
        .map(|row| {
            let mut event = review(row);
            event.insert("owner".into(), row["owner"].clone());
            event.insert("repo".into(), row["repo"].clone());
            event.insert("author_username".into(), row["author"].clone());
            event.insert("author_avatar_url".into(), row["author_avatar_url"].clone());
            event
        })
        .collect();
    let query = pool.query_scalar::<String>(sql!(
        "SELECT concat(owner, '/', repo)",
        [" COLLATE \"C\"", ""],
        " FROM repos ORDER BY 1"
    ));
    let repos = read(query.fetch_all()).await?;
    Ok(Json(json!({"events":events,"repos":repos})).into_response())
}

/// Why something failed is only for admins.
fn conceal(entry: &mut Value) {
    if let Some(entry) = entry.as_object_mut() {
        entry.remove("error");
        entry.remove("notes");
    }
}

/// Every review of a pull request with its comments, and people's replies.
async fn pull_request(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path((owner, repo, number)): Path<(String, String, i32)>,
) -> Reply {
    let store = store(&app)?;
    let Some((key, ..)) = registered(store, &owner, &repo).await? else {
        return not_found(format!("Repo {owner}/{repo} not found"));
    };
    let rows = async |sql: crate::db::Sql| -> Result<Vec<Value>> {
        let query = store
            .pool
            .query_scalar(sql)
            .bind(&key)
            .bind(&repo)
            .bind(number);
        read(query.fetch_all()).await
    };
    let events = rows(sql!(
        "SELECT ",
        object,
        event!("e"),
        " FROM review_events e WHERE owner=$1 AND repo=$2 AND pr_number=$3 \
         ORDER BY created_at DESC, id"
    ))
    .await?;
    let comments = rows(sql!(
        "SELECT ",
        object,
        "('id', id, 'review_id', review_id, 'path', path, 'line', line, \
         'severity', severity, 'category', category, 'title', title, 'body', body, \
         'github_comment_id', github_comment_id, 'created_at', created_at, 'details', ",
        ["details", "json(details)"],
        ") FROM review_comments \
         WHERE owner=$1 AND repo=$2 AND pr_number=$3 ORDER BY created_at, id"
    ))
    .await?;
    let replies = rows(sql!(
        "SELECT ",
        object,
        "('id', id, 'author', author, \
         'author_avatar_url', author_avatar_url, 'body', body, 'comment_path', comment_path, \
         'comment_line', comment_line, 'in_reply_to_id', in_reply_to_id, \
         'created_at', created_at) FROM pr_replies \
         WHERE owner=$1 AND repo=$2 AND pr_number=$3 ORDER BY created_at, id"
    ))
    .await?;
    let mut runs = rows(sql!(
        "SELECT ",
        object,
        "('id', id, 'review_id', review_id, 'status', status, \
         'error', error, ",
        [
            "'steps', steps, 'dropped', dropped",
            "'steps', json(steps), 'dropped', json(dropped)"
        ],
        ", 'duration_ms', duration_ms, 'created_at', created_at) \
         FROM review_runs WHERE owner=$1 AND repo=$2 AND pr_number=$3 ORDER BY created_at, id"
    ))
    .await?;
    let first = if events.is_empty() && !runs.is_empty() {
        rows(sql!(
            "SELECT ",
            object,
            "('pr_title', title, 'pr_url', url, 'author', author, \
             'author_avatar_url', '') FROM pull_requests \
             WHERE owner=$1 AND repo=$2 AND number=$3"
        ))
        .await?
        .pop()
        .or(Some(
            json!({"pr_title":"","pr_url":"","author":"","author_avatar_url":""}),
        ))
    } else {
        None
    };
    let Some(latest) = events.first().or(first.as_ref()) else {
        return not_found("No reviews for this PR".into());
    };
    if !user.admin {
        for run in &mut runs {
            conceal(run);
            for step in run["steps"].as_array_mut().into_iter().flatten() {
                conceal(step);
            }
        }
    }
    let mut by_review: HashMap<Option<i64>, Vec<Value>> = HashMap::new();
    for comment in comments {
        let review = comment["review_id"].as_i64();
        by_review.entry(review).or_default().push(comment);
    }
    let reviews: Vec<_> = events
        .iter()
        .map(|row| {
            let mut shown = review(row);
            let paths = row["reviewed_paths"].as_str().unwrap_or_default();
            let paths: Vec<String> = serde_json::from_str(paths).unwrap_or_default();
            shown.insert("reviewed_paths".into(), paths.into());
            let comments = by_review.remove(&row["id"].as_i64()).unwrap_or_default();
            shown.insert("comments".into(), comments.into());
            // Reviews by Python have none.
            let run = runs.iter_mut().find(|run| run["review_id"] == row["id"]);
            let (steps, dropped) = run.map_or((json!([]), json!([])), |run| {
                (run["steps"].take(), run["dropped"].take())
            });
            shown.insert("steps".into(), steps);
            shown.insert("dropped".into(), dropped);
            shown
        })
        .collect();
    // Those that ended without a review of their own.
    runs.retain(|run| run["review_id"].is_null());
    let body = json!({"runs":runs,"owner":owner,"repo":repo,"pr_number":number,"pr_title":latest["pr_title"],
        "pr_url":latest["pr_url"],"author_username":latest["author"],
        "author_avatar_url":latest["author_avatar_url"],"reviews":reviews,"replies":replies});
    Ok(Json(body).into_response())
}

async fn skipped(State(app): State<App>) -> Reply {
    let query = store(&app)?.pool.query_scalar::<Value>(sql!(
        "SELECT ",
        object,
        "('created_at', created_at, 'platform', platform, \
         'repository', repository, 'pr_number', pr_number, 'event', event, \
         'filter_name', filter_name, 'reason', reason) \
         FROM webhook_skips ORDER BY created_at DESC, id DESC LIMIT 500"
    ));
    Ok(Json(read(query.fetch_all()).await?).into_response())
}

/// Reviews, index runs and answers that are waiting or running.
async fn running(State(app): State<App>, Extension(user): Extension<User>) -> Json<Vec<Value>> {
    Json(app.board.list(user.admin))
}

#[derive(Deserialize)]
pub(crate) struct Period {
    #[serde(default)]
    period: String,
}

impl Period {
    /// When the period began, or nothing for all time.
    pub fn since(&self) -> Result<Option<f64>> {
        let days = match &*self.period {
            "day" => 1.0,
            "week" => 7.0,
            "month" => 30.0,
            _ => return Ok(None),
        };
        Ok(Some(now()? - days * DAY))
    }
}

async fn totals(store: &Store, format: &str, since: Option<f64>) -> Result<Vec<Value>> {
    let query = store
        .pool
        .query_scalar(TOTALS)
        .sqlite(concat!(
            "WITH e AS (SELECT strftime(CASE $1 WHEN 'YYYY-MM' THEN '%Y-%m'
            WHEN 'YYYY-MM-DD' THEN '%Y-%m-%d' WHEN '\"all\"' THEN 'all' ELSE '%G-W%V' END,
            created_at,'unixepoch') AS date,e.* ",
            reviews!(),
            "WHERE $2 IS NULL OR created_at >= $2),
         c AS (SELECT date, trim(value) AS name, count(*) AS n
         FROM e,json_each('[' || replace(json_quote(categories), ',', '\",\"') || ']')
         WHERE trim(value)<>'' GROUP BY 1,2)
         SELECT json_object('date', date, 'reviews', count(*), 'comments', sum(comments_posted),
         'blockers', sum(blockers), 'warnings', sum(warnings), 'suggestions', sum(suggestions),
         'lines_changed', sum(lines_changed), 'tokens_used', sum(tokens_used),
         'files_reviewed', sum(files_reviewed), 'duration_ms', sum(duration_ms), 'categories',
         json((SELECT json_group_object(name,n) FROM c WHERE c.date=e.date)))
         FROM e GROUP BY date ORDER BY date"
        ))
        .bind(format)
        .bind(since);
    read(query.fetch_all()).await
}

async fn stats(State(app): State<App>, Query(period): Query<Period>) -> Reply {
    let store = store(&app)?;
    // A fixed text as the format puts everything in one period.
    let all = totals(store, "\"all\"", period.since()?).await?.pop();
    let sum = |key: &str| all.as_ref().and_then(|t| t[key].as_u64()).unwrap_or(0);
    let reviews = sum("reviews");
    let average = sum("comments") as f64 / reviews.max(1) as f64;
    let categories = all.as_ref().map_or(json!({}), |t| t["categories"].clone());
    let query = store.pool.query_as::<(i64, i64)>(concat!(
        "SELECT (SELECT count(*) FROM repos), (SELECT count(*) FROM files f JOIN (SELECT repo, ",
        stored_owner!(),
        " AS stored FROM repos) r ON f.owner=r.stored AND f.repo=r.repo)"
    ));
    let (repos, files) = read(query.fetch_one()).await?;
    let links = read(store.link_count()).await.ok();
    // No page shows the number of groups, which takes long to find.
    let body = json!({"total_repos":repos,"total_files":files,"total_edges":links,
    "total_groups":null,"review_stats":{"total_reviews":reviews,
    "total_comments":sum("comments"),"total_blockers":sum("blockers"),
    "total_warnings":sum("warnings"),"total_suggestions":sum("suggestions"),
    "total_files_reviewed":sum("files_reviewed"),"total_lines_changed":sum("lines_changed"),
    "total_tokens":sum("tokens_used"),"avg_duration_ms":sum("duration_ms") / reviews.max(1),
    "categories":categories,"avg_comments_per_pr":rounded(average, 1)}});
    Ok(Json(body).into_response())
}

async fn timeseries(State(app): State<App>, Query(period): Query<Period>) -> Reply {
    let format = match &*period.period {
        "month" => "YYYY-MM",
        "week" => "IYYY-\"W\"IW",
        _ => "YYYY-MM-DD",
    };
    Ok(Json(totals(store(&app)?, format, None).await?).into_response())
}

pub(crate) fn routes() -> Router<App> {
    Router::new()
        .route("/api/repos", get(repos))
        .route(
            "/api/repos/{*path}",
            get(repo)
                .post(rules::create)
                .put(rules::update)
                .delete(rules::remove)
                .fallback(missing),
        )
        .route("/api/activity", get(activity))
        .route("/api/activity/skipped-webhooks", get(skipped))
        .route("/api/activity/running", get(running))
        .route("/api/activity/{owner}/{repo}/{number}", get(pull_request))
        .route("/api/stats", get(stats))
        .route("/api/stats/timeseries", get(timeseries))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_view_after_nested_owners() {
        assert_eq!(split("o"), None);
        assert_eq!(split("o/r"), Some(("o", "r", "")));
        assert_eq!(split("o/reviews"), Some(("o", "reviews", "")));
        assert_eq!(split("o/r/reviews"), Some(("o", "r", "reviews")));
        assert_eq!(split("a/b/r"), Some(("a/b", "r", "")));
        assert_eq!(split("a/b/r/files"), Some(("a/b", "r", "files")));
    }
}
