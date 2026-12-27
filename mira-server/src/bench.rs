//! Repeats past reviews to compare models, thinking levels and prompts: how many
//! of the good findings come back, and how many of the bad ones.
use crate::{
    Deployment, Result, client,
    command::rejects,
    delivery::{severity, title},
    github::{Github, Target, valid_name, valid_sha},
    local::{self, Local, Review},
    model::Model,
    progress::Usage,
    runtime,
    settings::Settings,
    store::Store,
    tools::{Source, Tools},
    walkthrough::authored,
};
use mira_core::{
    review::{Comment, KeyIssue, Plan},
    scheduler::{Platform, PullRequest},
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Instant};

const JSON: &str = "application/vnd.github+json";

/// What people did with a finding.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Label {
    /// The code under it changed before the merge.
    Accepted,
    /// Somebody dismissed it.
    Rejected,
    /// Merged without a reaction. It says little.
    Ignored,
}

#[derive(Deserialize, Serialize)]
struct Finding {
    path: String,
    line: u64,
    title: String,
    label: Label,
}

/// One reviewed commit of a pull request.
#[derive(Deserialize, Serialize)]
pub struct Case {
    repo: String,
    number: u64,
    sha: String,
    title: String,
    description: String,
    diff: String,
    findings: Vec<Finding>,
}

pub struct Collect {
    /// `owner/repo`
    pub repo: String,
    /// How many of the last pull requests to look at.
    pub limit: usize,
    pub token: String,
    pub github_api_url: String,
    /// Knows which findings were dismissed in a discussion.
    pub database_url: Option<String>,
}

#[derive(Deserialize)]
struct Pull {
    number: u64,
    title: String,
    body: Option<String>,
    merged_at: Option<String>,
    base: Commit,
}

#[derive(Deserialize)]
struct Commit {
    sha: String,
}

/// A comment on the diff, as GitHub returns it.
#[derive(Deserialize)]
struct Remark {
    id: u64,
    in_reply_to_id: Option<u64>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    path: String,
    /// Null once the code under it changed.
    line: Option<u64>,
    original_line: Option<u64>,
    #[serde(default)]
    original_commit_id: String,
}

fn github(api: &str, token: &str, http: Client) -> Result<Github> {
    Github::new(http, api, None, None, Some(token.into()))
}

fn parse<T: for<'a> Deserialize<'a>>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| "invalid GitHub response")
}

/// Reviewed commits of merged pull requests with what became of their findings.
/// Every finding on GitHub counts, whichever account posted it.
pub fn collect(options: &Collect) -> Result<Vec<Case>> {
    runtime()?.block_on(gather(options))
}

async fn gather(options: &Collect) -> Result<Vec<Case>> {
    let repo = &options.repo;
    if !repo
        .split_once('/')
        .is_some_and(|(owner, name)| valid_name(owner) && valid_name(name))
    {
        return Err("use owner/repo");
    }
    let github = github(&options.github_api_url, &options.token, client()?)?;
    let get = async |path: &str, accept| github.get(path, &options.token, accept).await;
    let store = match options.database_url.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(url) => Some(Store::open(url).await?),
    };
    let mut cases = vec![];
    let mut seen = 0;
    for page in 1.. {
        let list = format!("repos/{repo}/pulls?state=closed&per_page=100&page={page}");
        let pulls: Vec<Pull> = parse(&get(&list, JSON).await?)?;
        let last = pulls.len() < 100;
        for pull in pulls.into_iter().filter(|p| p.merged_at.is_some()) {
            if seen == options.limit {
                return Ok(cases);
            }
            seen += 1;
            let pr = PullRequest {
                platform: Platform::Github,
                repo: repo.clone(),
                number: pull.number.try_into().map_err(|_| "invalid number")?,
            };
            let mut remarks: Vec<Remark> = vec![];
            for page in 1.. {
                let number = pull.number;
                let list = format!("repos/{repo}/pulls/{number}/comments?per_page=100&page={page}");
                let more: Vec<Remark> = parse(&get(&list, JSON).await?)?;
                let last = more.len() < 100;
                remarks.extend(more);
                if last {
                    break;
                }
            }
            let dismissed = match &store {
                Some(store) => store.dismissed(&pr).await?,
                None => vec![],
            };
            for (sha, findings) in sort(&remarks, &dismissed) {
                let range = format!("repos/{repo}/compare/{}...{sha}", pull.base.sha);
                let diff = get(&range, "application/vnd.github.diff").await;
                let Some(diff) = diff.ok().and_then(|b| String::from_utf8(b).ok()) else {
                    eprintln!("Mithrandiff cannot read {repo}#{} at {sha}", pull.number);
                    continue;
                };
                cases.push(Case {
                    repo: repo.clone(),
                    number: pull.number,
                    sha: sha.into(),
                    title: pull.title.clone(),
                    description: authored(pull.body.as_deref().unwrap_or_default()),
                    diff,
                    findings,
                });
            }
        }
        if last {
            break;
        }
    }
    Ok(cases)
}

/// The findings of each reviewed commit. `dismissed` has paths and titles.
fn sort<'a>(
    remarks: &'a [Remark],
    dismissed: &[(String, String)],
) -> BTreeMap<&'a str, Vec<Finding>> {
    let mut commits: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for remark in remarks {
        let sha = &*remark.original_commit_id;
        if remark.in_reply_to_id.is_some() || severity(&remark.body).is_none() || !valid_sha(sha) {
            continue;
        }
        let title = title(&remark.body);
        let mut replies = remarks
            .iter()
            .filter(|r| r.in_reply_to_id == Some(remark.id));
        let rejected = replies.any(|reply| rejects(&reply.body))
            || dismissed
                .iter()
                .any(|(path, name)| (path, name) == (&remark.path, &title));
        let label = if rejected {
            Label::Rejected
        } else if remark.line.is_none() {
            Label::Accepted
        } else {
            Label::Ignored
        };
        commits.entry(sha).or_default().push(Finding {
            path: remark.path.clone(),
            line: remark.original_line.unwrap_or_default(),
            title,
            label,
        });
    }
    commits
}

/// Reviews every case with these options, one after the other. Posts nothing.
pub fn repeat(cases: &[Case], options: &Review, token: &str) -> Result<Value> {
    let document = local::document(options)?;
    let local = Local {
        model: options.model.clone().unwrap_or_default().trim().into(),
    };
    runtime()?.block_on(async {
        let deployment = Deployment::deserialize(&document).map_err(|_| "invalid configuration")?;
        let http = client()?;
        let github = github(&options.github_api_url, token, http.clone())?;
        let model = Model::new(deployment.llm, http)?.with(&local.model, "", "");
        let settings = match options.database_url.as_deref().map(str::trim) {
            None | Some("") => Settings::new(&document, model, true)?,
            Some(url) => {
                let dashboard = Store::open(url).await?.dashboard("").await?;
                Settings::layered(document, &dashboard, model, true, Some(&local))?
            }
        };
        let mut results = vec![];
        for (index, case) in cases.iter().enumerate() {
            eprintln!(
                "Reviewing {} of {}: {}#{}",
                index + 1,
                cases.len(),
                case.repo,
                case.number
            );
            let begun = Instant::now();
            let mut result = match review(&settings, &github, token, case).await {
                Ok(result) => result,
                Err(reason) => json!({"error":reason}),
            };
            result["repo"] = json!(case.repo);
            result["number"] = json!(case.number);
            result["sha"] = json!(case.sha);
            result["seconds"] = json!(begun.elapsed().as_secs());
            results.push(result);
        }
        Ok(json!({"model":settings.model.name(),"cases":results}))
    })
}

async fn review(settings: &Settings, github: &Github, token: &str, case: &Case) -> Result<Value> {
    let pr = PullRequest {
        platform: Platform::Github,
        repo: case.repo.clone(),
        number: case.number.try_into().map_err(|_| "invalid number")?,
    };
    if !case.repo.split('/').all(valid_name) || !valid_sha(&case.sha) {
        return Err("invalid repository or commit");
    }
    let mut config = settings.config.clone();
    config.title = case.title.clone();
    config.description = case.description.clone();
    let target = Target {
        github,
        pr: &pr,
        token,
        sha: &case.sha,
    };
    let plan = Plan::prepare(&case.diff, config, |s| s.chars().count() / 4)?;
    let tools = Tools::new(Source::Github(&target), &settings.config, &plan);
    let usage = Usage::default();
    let review = settings
        .model
        .review(plan, tools.as_ref(), false, false, usage);
    let report = review.await?;
    let outcome = &report.outcome;
    let mut old = vec![false; outcome.comments.len()];
    let findings: Vec<_> = case
        .findings
        .iter()
        .map(|finding| {
            let place = KeyIssue {
                issue: String::new(),
                path: finding.path.clone(),
                line: finding.line,
            };
            let mut found = false;
            for (comment, old) in outcome.comments.iter().zip(&mut old) {
                if place.concerns(comment) {
                    (found, *old) = (true, true);
                }
            }
            let dropped = outcome.dropped.iter().find(|d| place.concerns(&d.comment));
            let dropped = dropped.filter(|_| !found).map(|d| &d.reason);
            json!({"path":finding.path,"line":finding.line,"title":finding.title,
                "label":finding.label,"found":found,"dropped":dropped})
        })
        .collect();
    let new: Vec<&Comment> = outcome
        .comments
        .iter()
        .zip(old)
        .filter(|(_, old)| !old)
        .map(|(comment, _)| comment)
        .collect();
    let usage = &report.usage;
    Ok(
        json!({"findings":findings,"new":new,"errors":report.errors,"tokens":usage.tokens(),
        "failed_chunks":outcome.failed_chunks,"steps":usage.steps(true)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_what_became_of_a_finding() {
        let sha = "a".repeat(40);
        let finding = |id: u64, line: Value, title: &str| {
            json!({"id":id,"path":"a.rs","line":line,"original_line":id,"original_commit_id":sha,
                "body":format!("**Bug**  \n⚠️ Warning\n\n**{title}**\n\nText")})
        };
        let reply = |to: u64, body: &str| {
            json!({"id":90 + to,"in_reply_to_id":to,"path":"a.rs","line":1,"body":body,
                "original_commit_id":sha})
        };
        let remarks: Vec<Remark> = serde_json::from_value(json!([
            finding(1, json!(1), "Dismissed"),
            finding(2, json!(null), "Fixed"),
            finding(3, json!(3), "Merged"),
            finding(4, json!(null), "Discussed"),
            reply(1, "@mithrandiff reject"),
            reply(2, "I would not reject this"),
            json!({"id":5,"path":"a.rs","line":1,"body":"By a person","original_commit_id":sha}),
        ]))
        .unwrap();
        let commits = sort(&remarks, &[("a.rs".into(), "Discussed".into())]);
        let labels = commits[&*sha].iter().map(|f| (f.line, f.label));
        let expected = [
            (1, Label::Rejected),
            (2, Label::Accepted),
            (3, Label::Ignored),
            (4, Label::Rejected),
        ];
        assert!(labels.eq(expected));
    }
}
