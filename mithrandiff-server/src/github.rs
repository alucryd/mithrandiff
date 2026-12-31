//! Shared GitHub and Forgejo repository operations. Construct every request from a trusted API base and
//! validated repository coordinates, never from URLs supplied by a webhook.
mod forgejo;
use crate::{
    Result, base_url,
    command::{Actor, is_reply},
    fetch::{self, Snapshot},
    limited_body,
    progress::Usage,
    tools::LONGEST,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use mithrandiff_core::scheduler::{Platform, PullRequest};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use time::OffsetDateTime;
use tokio::sync::{Mutex, OnceCell};

pub(crate) struct Github {
    pub platform: Platform,
    base: String,
    pub client: Client,
    credentials: Credentials,
    slug: OnceCell<String>,
}

enum Credentials {
    Token(String),
    App { id: u64, key: EncodingKey },
}

/// Reaches requests only through `authorization`, which replaces it in time.
pub(crate) struct Token {
    installation: Option<u64>,
    current: Mutex<Issued>,
}

#[derive(Deserialize)]
struct Issued {
    token: String,
    /// None for a personal token, which cannot be replaced.
    #[serde(with = "time::serde::rfc3339::option")]
    expires_at: Option<OffsetDateTime>,
}

impl Issued {
    /// Early enough for a slow request or a clock that is a little off.
    fn expiring(&self) -> bool {
        self.expires_at
            .is_some_and(|at| at - OffsetDateTime::now_utc() < time::Duration::minutes(5))
    }
}

#[derive(Deserialize)]
pub(crate) struct Head {
    pub sha: String,
}

#[derive(Deserialize)]
pub(crate) struct State {
    pub head: Head,
    pub state: String,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default, deserialize_with = "labels")]
    pub labels: Vec<Label>,
    pub base: Branch,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub user: Option<Author>,
}

#[derive(Clone, Default, Deserialize)]
pub(crate) struct Author {
    pub login: String,
    #[serde(default)]
    pub avatar_url: String,
}

// Forgejo can return null for an unlabelled PR.
fn labels<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<Label>, D::Error> {
    Ok(Option::<Vec<Label>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
pub(crate) struct Label {
    pub name: String,
}

#[derive(Deserialize, Default)]
pub(crate) struct Branch {
    #[serde(rename = "ref")]
    pub name: String,
    pub sha: Option<String>,
    #[serde(default)]
    repo: Option<Visibility>,
}

#[derive(Deserialize)]
struct Visibility {
    private: Option<bool>,
}

impl State {
    /// Whether the repository is private, if known.
    pub fn private(&self) -> Option<bool> {
        self.base.repo.as_ref()?.private
    }
}

impl Github {
    pub fn new(
        client: Client,
        api: &str,
        id: Option<u64>,
        private_key: Option<String>,
        token: Option<String>,
    ) -> Result<Self> {
        let base = base_url(api)?;
        let credentials = match (id, private_key, token) {
            (Some(id), Some(pem), _) => {
                let pem = if let Some(path) = pem.strip_prefix('@') {
                    std::fs::read_to_string(path).map_err(|_| "could not read GitHub App key")?
                } else {
                    pem
                };
                let key = EncodingKey::from_rsa_pem(pem.as_bytes())
                    .map_err(|_| "invalid GitHub App key")?;
                Credentials::App { id, key }
            }
            (None, None, Some(token)) if !token.trim().is_empty() => Credentials::Token(token),
            _ => return Err("configure GitHub App ID and private key, or MITHRANDIFF_GIT_TOKEN"),
        };
        Ok(Self {
            platform: Platform::Github,
            client,
            base,
            credentials,
            slug: OnceCell::new(),
        })
    }

    pub fn repo_url(&self, repo: &str) -> Result<Url> {
        Url::parse(&format!("{}/repos/{repo}", self.base)).map_err(|_| "invalid repository URL")
    }

    pub fn needs_installation(&self) -> bool {
        matches!(self.credentials, Credentials::App { .. })
    }

    pub async fn token(&self, installation: Option<u64>) -> Result<Token> {
        Ok(Token {
            installation,
            current: Mutex::new(self.issue(installation).await?),
        })
    }

    /// The header for one request. Ask again for each, as a review can outlast its token.
    pub async fn authorization(&self, token: &Token) -> Result<String> {
        let mut current = token.current.lock().await;
        if current.expiring() {
            *current = self.issue(token.installation).await?;
        }
        let scheme = if self.is_forgejo() { "token" } else { "Bearer" };
        Ok(format!("{scheme} {}", current.token))
    }

    async fn issue(&self, installation: Option<u64>) -> Result<Issued> {
        match &self.credentials {
            Credentials::Token(token) => Ok(Issued {
                token: token.clone(),
                expires_at: None,
            }),
            Credentials::App { id, key } => {
                let installation = installation.ok_or("missing installation")?;
                let response = self
                    .client
                    .post(format!(
                        "{}/app/installations/{installation}/access_tokens",
                        self.base
                    ))
                    .bearer_auth(app_jwt(*id, key)?)
                    .send()
                    .await
                    .and_then(|r| r.error_for_status())
                    .map_err(|_| "installation token request failed")?;
                let bytes = limited_body(response, 1024 * 1024).await?;
                serde_json::from_slice(&bytes).map_err(|_| "invalid installation token response")
            }
        }
    }

    /// The App's own handle. A failed lookup is retried on the next mention.
    pub async fn slug(&self) -> Option<&str> {
        if self.is_forgejo() {
            return self.forgejo_login().await.ok();
        }
        let Credentials::App { id, key } = &self.credentials else {
            return None;
        };
        let lookup = self.slug.get_or_try_init(|| async {
            #[derive(Deserialize)]
            struct App {
                slug: String,
            }
            let response = self
                .client
                .get(format!("{}/app", self.base))
                .bearer_auth(app_jwt(*id, key)?)
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|_| "app lookup failed")?;
            serde_json::from_slice::<App>(&limited_body(response, 1024 * 1024).await?)
                .map(|app| app.slug)
                .map_err(|_| "invalid app response")
        });
        match lookup.await {
            Ok(slug) => Some(slug),
            Err(reason) => {
                eprintln!("Mithrandiff App handle unavailable: {reason}");
                None
            }
        }
    }

    /// Where the App is installed. A failed page fails the whole list, so that nothing
    /// looks uninstalled by mistake.
    pub async fn installations(&self) -> Result<Vec<i32>> {
        let Credentials::App { id, key } = &self.credentials else {
            return Err("GitHub App not configured");
        };
        let found = self
            .list("app/installations", &app_jwt(*id, key)?, |page| page)
            .await?;
        let ids = found.iter().map(|one| one["id"].as_i64()?.try_into().ok());
        ids.collect::<Option<_>>().ok_or("invalid installation")
    }

    /// The repositories of an installation.
    pub async fn installed(&self, installation: i32) -> Result<Vec<Value>> {
        let issued = self.issue(u64::try_from(installation).ok()).await?;
        self.list(
            "installation/repositories",
            &issued.token,
            |page| &page["repositories"],
        )
        .await
    }

    async fn list(
        &self,
        path: &str,
        token: &str,
        rows: impl Fn(&Value) -> &Value,
    ) -> Result<Vec<Value>> {
        let mut found = vec![];
        for page in 1.. {
            let url = format!("{}/{path}?per_page=100&page={page}", self.base);
            let request = self.client.get(url).bearer_auth(token).send();
            let body = fetch::json(request.await.map_err(|_| "GitHub request failed")?).await?;
            let more = rows(&body).as_array().ok_or("invalid GitHub list")?;
            found.extend_from_slice(more);
            if more.len() < 100 {
                break;
            }
        }
        Ok(found)
    }

    /// Any lookup failure except an unknown collaborator is an error.
    pub async fn can_write(&self, repo: &str, login: &str, token: &Token) -> Result<bool> {
        #[derive(Deserialize)]
        struct Access {
            permission: String,
        }
        let response = self
            .client
            .get(format!(
                "{}/repos/{repo}/collaborators/{login}/permission",
                self.base
            ))
            .header("Authorization", self.authorization(token).await?)
            .send()
            .await
            .map_err(|_| "permission lookup failed")?;
        if response.status() == 404 {
            return Ok(false);
        }
        if self.is_forgejo() && response.status() == 403 {
            return Err(
                "Forgejo denied permission lookup. Configure commands.allowed_users for trusted users",
            );
        }
        let response = response
            .error_for_status()
            .map_err(|_| "permission lookup failed")?;
        let access: Access = serde_json::from_slice(&limited_body(response, 1024 * 1024).await?)
            .map_err(|_| "invalid permission response")?;
        Ok(matches!(
            access.permission.as_str(),
            "admin" | "owner" | "maintain" | "push" | "write"
        ))
    }

    pub async fn get(&self, path: &str, token: &Token, accept: &str) -> Result<Vec<u8>> {
        let url = format!("{}/{path}", self.base);
        let response = self
            .client
            .get(url)
            .header("Authorization", self.authorization(token).await?)
            .header("Accept", if self.is_forgejo() { "*/*" } else { accept })
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| {
                if self.is_forgejo() {
                    "Forgejo request failed"
                } else {
                    "GitHub request failed"
                }
            })?;
        limited_body(response, 16 * 1024 * 1024).await
    }

    pub async fn state(&self, pr: &PullRequest, token: &Token) -> Result<State> {
        let path = format!("repos/{}/pulls/{}", pr.repo, pr.number);
        let bytes = self
            .get(&path, token, "application/vnd.github+json")
            .await?;
        let state: State =
            serde_json::from_slice(&bytes).map_err(|_| "invalid pull request response")?;
        if !valid_sha(&state.head.sha) {
            return Err("invalid head SHA");
        }
        Ok(state)
    }

    pub async fn diff(&self, pr: &PullRequest, token: &Token) -> Result<String> {
        let suffix = if self.is_forgejo() { ".diff" } else { "" };
        let path = format!("repos/{}/pulls/{}{suffix}", pr.repo, pr.number);
        let bytes = self
            .get(&path, token, "application/vnd.github.diff")
            .await?;
        String::from_utf8(bytes).map_err(|_| "invalid diff encoding")
    }
}

/// What a repository says about itself.
#[derive(Deserialize)]
pub(crate) struct Home {
    pub private: bool,
    #[serde(default = "yes")]
    pub has_issues: bool,
    html_url: String,
}

fn yes() -> bool {
    true
}

impl Github {
    pub async fn home(&self, repo: &str, token: &Token) -> Result<Home> {
        fetch::json(self.read(repo, &[], "", token).await?).await
    }

    /// The page with the lines of a finding.
    pub fn link(&self, home: &Home, sha: &str, finding: &Value) -> String {
        let Ok(mut url) = Url::parse(&home.html_url) else {
            return String::new();
        };
        let folders: &[&str] = match self.is_forgejo() {
            true => &["src", "commit"],
            false => &["blob"],
        };
        let path = finding["path"].as_str().unwrap_or_default();
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.extend(folders).push(sha).extend(path.split('/'));
        }
        let first = finding["line"].as_u64().unwrap_or(1);
        let last = finding["end_line"].as_u64().filter(|last| *last > first);
        let last = last.map(|last| format!("-L{last}")).unwrap_or_default();
        url.set_fragment(Some(&format!("L{first}{last}")));
        url.into()
    }

    /// Returns its address. An error says whether the issue may exist anyway.
    pub async fn open_issue(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        token: &Token,
    ) -> std::result::Result<String, (&'static str, bool)> {
        #[derive(Deserialize)]
        struct Issue {
            html_url: String,
        }
        let mut url = self.repo_url(repo).map_err(|reason| (reason, false))?;
        if let Ok(mut path) = url.path_segments_mut() {
            path.push("issues");
        }
        let authorization = self.authorization(token).await;
        let authorization = authorization.map_err(|reason| (reason, false))?;
        let response = self
            .client
            .post(url)
            .header("Authorization", authorization)
            .timeout(Duration::from_secs(10))
            .json(&json!({"title":title,"body":body}))
            .send()
            .await
            .map_err(|_| ("No answer. Check whether the issue was opened", true))?;
        match response.status().as_u16() {
            200..300 => (),
            401 | 403 | 404 => {
                let reason = "Refused. The App or token needs permission to write issues";
                return Err((reason, false));
            }
            500.. => return Err(("No answer. Check whether the issue was opened", true)),
            _ => return Err(("The issue was rejected", false)),
        }
        let issue: Result<Issue> = fetch::json(response).await;
        let issue =
            issue.map_err(|_| ("The issue was opened, but its address is unknown", true))?;
        Ok(issue.html_url)
    }
}

impl Target<'_> {
    /// The changes since this commit. None if it is no longer part of the branch, as
    /// after a rebase.
    pub async fn since(&self, commit: &str) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct Comparison {
            status: String,
        }
        if self.github.is_forgejo() || !valid_sha(commit) || commit == self.sha {
            return Ok(None);
        }
        let path = format!("repos/{}/compare/{commit}...{}", self.pr.repo, self.sha);
        let read = async |accept| self.github.get(&path, self.token, accept).await;
        let found = read("application/vnd.github+json").await?;
        let found: Comparison =
            serde_json::from_slice(&found).map_err(|_| "invalid comparison response")?;
        if found.status != "ahead" {
            return Ok(None);
        }
        let diff = read("application/vnd.github.diff").await?;
        let diff = String::from_utf8(diff).map_err(|_| "invalid diff encoding")?;
        Ok(Some(diff))
    }
}

/// The time in GitHub's format.
fn now() -> Result<String> {
    OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| "invalid time")
}

fn app_jwt(id: u64, key: &EncodingKey) -> Result<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "invalid clock")?
        .as_secs();
    let claims = json!({"iat":now.saturating_sub(60),"exp":now+540,"iss":id.to_string()});
    encode(&Header::new(Algorithm::RS256), &claims, key).map_err(|_| "app signing failed")
}

/// Safe as one URL path segment.
pub fn valid_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

pub fn valid_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

const CHECK: &str = "Mithrandiff";

pub(crate) struct OwnCheck {
    pub id: u64,
    /// Whether it ended with a score.
    pub scored: bool,
}

/// Only send mutating requests once. A missing reply does not imply rejection.
pub(crate) struct Target<'a> {
    pub github: &'a Github,
    pub pr: &'a PullRequest,
    pub token: &'a Token,
    pub sha: &'a str,
}

/// Names and results.
type Checks = Vec<(String, String)>;

impl Target<'_> {
    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::RequestBuilder> {
        let url = format!("{}/repos/{}/{}", self.github.base, self.pr.repo, path);
        let authorization = self.github.authorization(self.token).await?;
        Ok(self
            .github
            .client
            .request(method, url)
            .header("Authorization", authorization)
            .timeout(Duration::from_secs(10)))
    }

    /// The results of CI, once it is done or after this long.
    pub async fn final_checks(&self, patience: Duration, usage: &Usage) -> Result<Checks> {
        let end = Instant::now() + patience;
        let mut pause = Duration::from_secs(1);
        let mut step: Option<Usage> = None;
        // The review took a while, so what is done by now counts as done.
        let mut calm = true;
        loop {
            let (found, running) = self.checks().await?;
            // A job that needs another one shows up only after that one, so look twice
            // if we saw something running.
            if !running && calm {
                return Ok(found);
            }
            calm = !running;
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if let Some(step) = step.filter(|_| running) {
                    step.note("CI was not done in time".into());
                }
                return Ok(found);
            }
            step.get_or_insert_with(|| usage.open("ci"));
            let next = if calm { Duration::from_secs(3) } else { pause };
            tokio::time::sleep(next.min(left)).await;
            pause = (pause * 2).min(Duration::from_secs(30));
        }
    }

    /// The name and result of each check on this commit but ours, and whether one
    /// still runs. One that waits for a person does not count as running.
    pub async fn checks(&self) -> Result<(Checks, bool)> {
        if self.github.is_forgejo() {
            let mut others = self.forgejo_statuses().await?;
            others.retain(|s| s.context != CHECK);
            let running = others.iter().any(|s| s.status == "pending");
            let others = others.into_iter().map(|s| (s.context, s.status));
            return Ok((others.collect(), running));
        }
        #[derive(Deserialize)]
        struct Found {
            check_runs: Vec<Run>,
        }
        #[derive(Deserialize)]
        struct Run {
            name: String,
            status: String,
            conclusion: Option<String>,
        }
        let accept = "application/vnd.github+json";
        let mut others: Vec<Run> = vec![];
        for page in 1.. {
            let path = format!(
                "repos/{}/commits/{}/check-runs?per_page=100&page={page}",
                self.pr.repo, self.sha
            );
            let found = self.github.get(&path, self.token, accept).await?;
            let found: Found =
                serde_json::from_slice(&found).map_err(|_| "invalid checks response")?;
            let last = found.check_runs.len() < 100;
            others.extend(found.check_runs);
            if last {
                break;
            }
        }
        others.retain(|r| r.name != CHECK);
        let running = others
            .iter()
            .any(|r| !matches!(&*r.status, "completed" | "waiting"));
        let others = others
            .into_iter()
            .map(|r| (r.name, r.conclusion.unwrap_or(r.status)));
        Ok((others.collect(), running))
    }

    /// Our newest check on this commit.
    pub async fn own_check(&self) -> Result<Option<OwnCheck>> {
        if self.github.is_forgejo() {
            return Ok(self
                .forgejo_statuses()
                .await?
                .into_iter()
                .find(|s| s.context == CHECK)
                .map(|s| OwnCheck {
                    id: 0,
                    scored: matches!(s.status.as_str(), "success" | "failure")
                        && s.description.ends_with("/5"),
                }));
        }
        let path = format!(
            "repos/{}/commits/{}/check-runs?check_name={CHECK}&per_page=100",
            self.pr.repo, self.sha
        );
        let accept = "application/vnd.github+json";
        let found = self.github.get(&path, self.token, accept).await?;
        let found: serde_json::Value =
            serde_json::from_slice(&found).map_err(|_| "invalid checks response")?;
        let runs = found["check_runs"].as_array().ok_or("missing checks")?;
        let newest = runs.iter().max_by_key(|run| run["id"].as_u64());
        Ok(newest.and_then(|run| {
            let title = run["output"]["title"].as_str().unwrap_or_default();
            Some(OwnCheck {
                id: run["id"].as_u64()?,
                scored: run["status"] == "completed" && title.ends_with("/5"),
            })
        }))
    }

    /// Whether this check of ours still has no result.
    pub async fn unfinished(&self, id: u64) -> Result<bool> {
        if self.github.is_forgejo() {
            let statuses = self.forgejo_statuses().await?;
            return Ok(statuses
                .iter()
                .any(|s| s.context == CHECK && s.status == "pending"));
        }
        let path = format!("repos/{}/check-runs/{id}", self.pr.repo);
        let accept = "application/vnd.github+json";
        let found = self.github.get(&path, self.token, accept).await?;
        let found: Value = serde_json::from_slice(&found).map_err(|_| "invalid check response")?;
        Ok(found["status"] != "completed")
    }

    /// Show that a review is waiting for others to finish.
    pub async fn queue(&self) -> Result<u64> {
        if self.github.is_forgejo() {
            return self.status("pending", "Code Review Queued").await;
        }
        self.check(json!({
            "name":CHECK,"head_sha":self.sha,"status":"queued",
            "output":{"title":"Code Review Queued","summary":"Mithrandiff will start when other reviews finish."}
        }))
        .await
    }

    /// Start a check, or continue the one that was queued.
    pub async fn start(&self, queued: Option<u64>) -> Result<u64> {
        if self.github.is_forgejo() {
            // Commit statuses are identified by SHA and context. A queued status is already pending.
            return match queued {
                Some(id) => Ok(id),
                None => self.status("pending", "Code Review In Progress").await,
            };
        }
        let mut body = json!({
            "name":CHECK,"status":"in_progress","started_at":now()?,
            "output":{"title":"Code Review In Progress","summary":"Mithrandiff is analyzing your code changes…"}
        });
        let Some(id) = queued else {
            body["head_sha"] = json!(self.sha);
            return self.check(body).await;
        };
        // The check exists even if this fails, so it must still be finished.
        let updated = match self
            .request(reqwest::Method::PATCH, &format!("check-runs/{id}"))
            .await
        {
            Ok(request) => request.json(&body).send().await.ok(),
            Err(_) => None,
        };
        if updated.is_none_or(|r| r.status() != 200) {
            eprintln!("Mithrandiff check {id} may still look queued");
        }
        Ok(id)
    }

    async fn check(&self, body: serde_json::Value) -> Result<u64> {
        let response = self
            .request(reqwest::Method::POST, "check-runs")
            .await?
            .json(&body)
            .send()
            .await
            .map_err(|_| "check creation unconfirmed")?;
        if response.status() != 201 {
            return Err("check creation rejected");
        }
        let bytes = limited_body(response, 512 * 1024).await?;
        #[derive(Deserialize)]
        struct Check {
            id: u64,
        }
        serde_json::from_slice::<Check>(&bytes)
            .map(|c| c.id)
            .map_err(|_| "missing check ID")
    }

    pub async fn finish(
        &self,
        id: u64,
        conclusion: &str,
        title: &str,
        summary: &str,
    ) -> Result<()> {
        if self.github.is_forgejo() {
            let state = match conclusion {
                "success" | "neutral" => "success",
                "failure" | "cancelled" => "failure",
                _ => "error",
            };
            return self.status(state, title).await.map(drop);
        }
        let body = json!({
            "status":"completed","conclusion":conclusion,"completed_at":now()?,
            "output":{"title":title,"summary":summary}
        });
        let response = self
            .request(reqwest::Method::PATCH, &format!("check-runs/{id}"))
            .await?
            .json(&body)
            .send()
            .await
            .map_err(|_| "check completion unconfirmed")?;
        if response.status() != 200 {
            return Err("check completion rejected");
        }
        Ok(())
    }

    pub async fn post(&self, slug: &str, body: &serde_json::Value) -> Option<u16> {
        let path = format!("pulls/{}/{}", self.pr.number, slug);
        self.request(reqwest::Method::POST, &path)
            .await
            .ok()?
            .json(body)
            .send()
            .await
            .ok()
            .map(|r| r.status().as_u16())
    }

    /// Write to the pull request's issue. Removing a missing label succeeds.
    pub async fn issue(
        &self,
        method: reqwest::Method,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<()> {
        self.write(method, &format!("issues/{}/{path}", self.pr.number), body)
            .await
    }

    async fn write(&self, method: reqwest::Method, path: &str, body: &Value) -> Result<()> {
        let (unconfirmed, rejected) = if self.github.is_forgejo() {
            ("Forgejo write unconfirmed", "Forgejo write rejected")
        } else {
            ("GitHub write unconfirmed", "GitHub write rejected")
        };
        let missing_ok = method == reqwest::Method::DELETE;
        let status = self
            .request(method, path)
            .await?
            .json(body)
            .send()
            .await
            .map_err(|_| unconfirmed)?
            .status();
        if status.is_success() || (missing_ok && status == 404) {
            Ok(())
        } else {
            Err(rejected)
        }
    }

    pub async fn review_comment(&self, id: u64) -> Result<ReviewComment> {
        let response = self
            .request(reqwest::Method::GET, &format!("pulls/comments/{id}"))
            .await?
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| "comment lookup failed")?;
        serde_json::from_slice(&limited_body(response, 1024 * 1024).await?)
            .map_err(|_| "invalid comment response")
    }

    pub async fn set_description(&self, text: &str) -> Result<()> {
        let path = format!("pulls/{}", self.pr.number);
        self.write(reqwest::Method::PATCH, &path, &json!({"body":text}))
            .await
    }

    /// The ID and text of our comment with one of these markers. Never one by
    /// someone else, whatever it contains.
    pub async fn own_comment(&self, markers: &[&str]) -> Result<Option<(u64, String)>> {
        if self.github.is_forgejo() {
            return self.forgejo_own_comment(markers).await;
        }
        const QUERY: &str = r#"query($owner:String!,$repo:String!,$number:Int!,$cursor:String){
            repository(owner:$owner,name:$repo){ pullRequest(number:$number){
                comments(first:100,after:$cursor){
                    pageInfo{hasNextPage endCursor}
                    nodes{databaseId viewerDidAuthor body}
                }
            }}
        }"#;
        let (owner, repo) = self.pr.repo.split_once('/').ok_or("invalid repository")?;
        let mut cursor = serde_json::Value::Null;
        for _ in 0..50 {
            let variables =
                json!({"owner":owner,"repo":repo,"number":self.pr.number,"cursor":cursor});
            let data = self.graphql(QUERY, variables).await?;
            let page = &data["data"]["repository"]["pullRequest"]["comments"];
            let nodes = page["nodes"].as_array().ok_or("missing comments")?;
            let found = nodes
                .iter()
                .find(|c| {
                    c["viewerDidAuthor"] == true
                        && c["body"]
                            .as_str()
                            .is_some_and(|b| markers.iter().any(|m| b.contains(m)))
                })
                .and_then(|c| Some((c["databaseId"].as_u64()?, c["body"].as_str()?.into())));
            if found.is_some() || page["pageInfo"]["hasNextPage"] != true {
                return Ok(found);
            }
            cursor = page["pageInfo"]["endCursor"].clone();
        }
        Ok(None)
    }

    /// Update our comment with this marker, or add it.
    pub async fn upsert(&self, markers: &[&str], text: &str) -> Result<()> {
        match self.own_comment(markers).await? {
            Some((id, _)) => self.edit_comment(id, text).await,
            None => {
                let path = format!("issues/{}/comments", self.pr.number);
                self.write(reqwest::Method::POST, &path, &json!({"body":text}))
                    .await
            }
        }
    }

    pub async fn edit_comment(&self, id: u64, text: &str) -> Result<()> {
        let path = format!("issues/comments/{id}");
        self.write(reqwest::Method::PATCH, &path, &json!({"body":text}))
            .await
    }

    async fn graphql(
        &self,
        query: &str,
        variables: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let base = &self.github.base;
        let url = match base.strip_suffix("/api/v3") {
            Some(host) => format!("{host}/api/graphql"),
            None => format!("{base}/graphql"),
        };
        let response = self
            .github
            .client
            .post(url)
            .header(
                "Authorization",
                self.github.authorization(self.token).await?,
            )
            .json(&json!({"query":query,"variables":variables}))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| "GraphQL request failed")?;
        let data: serde_json::Value =
            serde_json::from_slice(&limited_body(response, 8 * 1024 * 1024).await?)
                .map_err(|_| "invalid GraphQL response")?;
        if data["errors"].is_null() {
            Ok(data)
        } else {
            Err("GraphQL request incomplete")
        }
    }

    pub async fn resolve(&self, thread: &str) -> Result<()> {
        if self.github.is_forgejo() {
            return Err("Forgejo cannot resolve threads via the API");
        }
        const MUTATION: &str =
            "mutation($id:ID!){resolveReviewThread(input:{threadId:$id}){thread{isResolved}}}";
        let data = self.graphql(MUTATION, json!({"id":thread})).await?;
        if data["data"]["resolveReviewThread"]["thread"]["isResolved"] == true {
            Ok(())
        } else {
            Err("thread not resolved")
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        // GitHub also accepts the commit as the tree.
        Snapshot {
            commit: self.sha.into(),
            tree: self.sha.into(),
        }
    }

    /// A text file at the reviewed commit.
    pub async fn file(&self, path: &str) -> Result<String> {
        self.github
            .file(&self.pr.repo, self.sha, path, LONGEST, self.token)
            .await?
            .ok_or("file is missing, too large or not text")
    }

    /// Every comment on a line of the diff, by anyone.
    pub async fn review_comments(&self) -> Result<Vec<ReviewComment>> {
        if self.github.is_forgejo() {
            return self.forgejo_comments().await;
        }
        let mut comments = vec![];
        for page in 1.. {
            let path = format!("pulls/{}/comments?per_page=100&page={page}", self.pr.number);
            let response = self
                .request(reqwest::Method::GET, &path)
                .await?
                .send()
                .await
                .and_then(|r| r.error_for_status())
                .map_err(|_| "comment lookup failed")?;
            let batch: Vec<ReviewComment> =
                serde_json::from_slice(&limited_body(response, 16 * 1024 * 1024).await?)
                    .map_err(|_| "invalid comment response")?;
            let last = batch.len() < 100;
            comments.extend(batch);
            if last {
                break;
            }
        }
        Ok(comments)
    }

    /// Unresolved threads the bot opened, including outdated ones.
    pub async fn threads(&self) -> Result<Vec<Thread>> {
        let mut threads = self.all_threads().await?;
        threads.retain(|t| !t.resolved);
        Ok(threads)
    }

    /// Every thread the bot opened.
    pub async fn all_threads(&self) -> Result<Vec<Thread>> {
        if self.github.is_forgejo() {
            return self.forgejo_threads().await;
        }
        const QUERY: &str = r#"query($owner:String!,$repo:String!,$number:Int!,$cursor:String){
            viewer { login }
            repository(owner:$owner,name:$repo){ pullRequest(number:$number){
                reviewThreads(first:100,after:$cursor){
                    pageInfo{hasNextPage endCursor}
                    nodes{id isResolved isOutdated comments(first:1){nodes{id databaseId author{login} path line originalLine body}}
                        replies:comments(last:50){nodes{id author{__typename login ... on User{databaseId}} body}}}
                }
            }}
        }"#;
        let (owner, repo) = self.pr.repo.split_once('/').ok_or("invalid repository")?;
        let mut threads = vec![];
        let mut cursor = None::<String>;
        let mut seen = std::collections::HashSet::new();
        loop {
            let variables =
                json!({"owner":owner,"repo":repo,"number":self.pr.number,"cursor":cursor});
            let data = self.graphql(QUERY, variables).await?;
            let viewer = data["data"]["viewer"]["login"]
                .as_str()
                .ok_or("missing viewer")?
                .trim_end_matches("[bot]");
            let page = &data["data"]["repository"]["pullRequest"]["reviewThreads"];
            for thread in page["nodes"].as_array().ok_or("missing review threads")? {
                let first = &thread["comments"]["nodes"][0];
                let Some(author) = first["author"]["login"].as_str() else {
                    continue;
                };
                if !author
                    .trim_end_matches("[bot]")
                    .eq_ignore_ascii_case(viewer)
                {
                    continue;
                }
                let mut replies = vec![];
                let mut said = vec![];
                for reply in thread["replies"]["nodes"].as_array().into_iter().flatten() {
                    let text = reply["body"].as_str().unwrap_or_default();
                    if is_reply(text) {
                        // What came before has its answer.
                        replies.clear();
                    } else if reply["id"] != first["id"]
                        && reply["author"]["__typename"] == "User"
                        && let Some(login) = reply["author"]["login"].as_str()
                    {
                        let id = reply["author"]["databaseId"].as_u64().unwrap_or_default();
                        let actor = Actor {
                            login: login.into(),
                            id,
                            ..Actor::default()
                        };
                        said.push((actor.clone(), text.to_owned()));
                        replies.push((actor, text.to_owned()));
                    }
                }
                threads.push(Thread {
                    comment: first["databaseId"].as_u64().unwrap_or_default(),
                    replies,
                    said,
                    id: thread["id"].as_str().unwrap_or_default().into(),
                    root: first["id"].as_str().unwrap_or_default().into(),
                    resolved: thread["isResolved"] != false,
                    outdated: thread["isOutdated"] != false,
                    path: first["path"].as_str().unwrap_or_default().into(),
                    line: first["line"]
                        .as_u64()
                        .or_else(|| first["originalLine"].as_u64())
                        .unwrap_or_default(),
                    body: first["body"].as_str().unwrap_or_default().into(),
                });
            }
            if !page["pageInfo"]["hasNextPage"]
                .as_bool()
                .ok_or("missing page info")?
            {
                break;
            }
            let next = page["pageInfo"]["endCursor"]
                .as_str()
                .ok_or("missing cursor")?;
            if !seen.insert(next.to_owned()) {
                return Err("repeated thread cursor");
            }
            cursor = Some(next.into());
        }
        Ok(threads)
    }
}

#[derive(Default, Deserialize)]
pub(crate) struct ReviewComment {
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub resolver: Option<Value>,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub path: String,
    pub line: Option<u64>,
    pub original_line: Option<u64>,
    pub pull_request_review_id: Option<u64>,
    /// The comment that opened the thread. Forgejo does not have this.
    pub in_reply_to_id: Option<u64>,
    pub user: Option<Actor>,
}

#[derive(Default)]
pub(crate) struct Thread {
    pub id: String,
    /// Node ID of the comment that opened the thread.
    pub root: String,
    /// Its other ID, which replies need.
    pub comment: u64,
    /// What people wrote since our last answer.
    pub replies: Vec<(Actor, String)>,
    /// Everything that people wrote, also before that. Empty on Forgejo.
    pub said: Vec<(Actor, String)>,
    pub resolved: bool,
    pub outdated: bool,
    pub path: String,
    pub line: u64,
    pub body: String,
}
