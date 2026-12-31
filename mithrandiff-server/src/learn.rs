//! Learn from a merged pull request: which findings stood, and what people
//! wrote in their own reviews.
use crate::{
    Result, Shared,
    command::{addressed, complete, is_reply, room},
    delivery::{metadata, severity},
    github::Target,
    store::{Event, Merge},
};
use mithrandiff_core::{
    review::learn::{Suggestion, request, suggestions},
    scheduler::PullRequest,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::sync::watch;

pub(crate) async fn run(
    shared: Arc<Shared>,
    pr: PullRequest,
    installation: Option<u64>,
    merge: Merge,
    closing: watch::Receiver<()>,
) {
    if let Err(reason) = execute(&shared, &pr, installation, &merge, closing).await {
        eprintln!(
            "Mithrandiff learning failed for {}#{}: {reason}",
            pr.repo, pr.number
        );
    }
}

async fn execute(
    shared: &Shared,
    pr: &PullRequest,
    installation: Option<u64>,
    merge: &Merge,
    closing: watch::Receiver<()>,
) -> Result<()> {
    let store = shared.store.as_ref().ok_or("missing database")?;
    let token = shared.github.token(installation).await?;
    let target = Target {
        github: &shared.github,
        pr,
        token: &token,
        sha: "",
    };
    // A merge is only learned from once, so do not record half of it.
    let threads = target.all_threads().await?;
    let findings: Vec<Event> = threads
        .iter()
        .filter_map(|thread| {
            let (category, severity, title) = metadata(thread);
            (!category.is_empty()).then(|| Event {
                path: thread.path.clone(),
                line: thread.line,
                category,
                severity,
                title,
                signal: "accepted",
                actor: merge.by.clone(),
            })
        })
        .collect();
    let mut human = vec![];
    for comment in target.review_comments().await? {
        let body = comment.body.trim();
        let user = comment.user.unwrap_or_default();
        // An answer to a finding would only teach Mithrandiff what it already found.
        // Forgejo has one thread for each line.
        let mut found = threads.iter().filter(|t| severity(&t.body).is_some());
        let answer = found.any(|t| match comment.in_reply_to_id {
            Some(root) => root == t.comment,
            None => {
                shared.github.is_forgejo()
                    && (&*t.path, Some(t.line)) == (&*comment.path, comment.line)
            }
        });
        // Mithrandiff's own comments, other bots and commands say nothing about how
        // this team reviews. With a personal token Mithrandiff is a normal user.
        if answer
            || body.is_empty()
            || user.kind == "Bot"
            || shared.is_self(&user.login)
            || is_reply(body)
            || severity(body).is_some()
            || addressed(body, &shared.names(body).await).is_some()
        {
            continue;
        }
        human.push(Event {
            path: comment.path,
            line: comment.line.or(comment.original_line).unwrap_or_default(),
            category: "human_review",
            severity: "",
            title: body.chars().take(2000).collect(),
            signal: "human_review",
            actor: user.login,
        });
    }
    let reviewed = !human.is_empty();
    if !store.merged(pr, merge, findings, human).await? || !reviewed {
        return Ok(());
    }
    let settings = shared.settings(&pr.repo).await;
    let (comments, decided) = store
        .human_reviews(pr, settings.config.llm.include_author_metadata)
        .await?;
    let Some((messages, count)) = request(&comments, &decided, room(&settings)) else {
        return Ok(());
    };
    let reply = complete(
        shared,
        &settings,
        (pr, "learning"),
        messages,
        Some(0.0),
        true,
        closing,
    )
    .await?;
    let rules = suggestions(&reply)
        .ok_or("invalid model answer")?
        .into_iter()
        .map(|(text, evidence)| Suggestion {
            // Keyed by its text, so a decision never carries over to another rule.
            pattern: format!(
                "__llm_pattern_{}__",
                &hex::encode(Sha256::digest(&text))[..16]
            ),
            text,
            source: "human_pattern",
            category: "human_review".into(),
            samples: evidence.max(count),
        })
        .collect();
    store.suggest(pr, rules).await
}
