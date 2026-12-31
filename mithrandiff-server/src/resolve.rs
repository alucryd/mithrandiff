//! Close Mithrandiff's own threads once the model confirms the finding is gone.
//! Runs before the review, which is told what is still open.
use crate::{
    Result, Shared,
    delivery::{severity, title},
    github::Target,
    progress::Usage,
    settings::Settings,
};
use futures_util::{StreamExt, stream};
use mithrandiff_core::review::{
    instruct,
    verify::{FileIssues, Issue, requests},
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(crate) async fn run(
    shared: &Shared,
    settings: &Settings,
    target: &Target<'_>,
    usage: &Usage,
) -> Result<Value> {
    let mut files: Vec<FileIssues> = vec![];
    let mut checked = 0;
    for thread in target.threads().await? {
        // With a personal token the viewer is a person. The badge separates
        // Mithrandiff's findings from comments they wrote themselves.
        if thread.id.is_empty() || severity(&thread.body).is_none() {
            continue;
        }
        checked += 1;
        let issue = Issue {
            id: thread.id,
            line: thread.line,
            outdated: thread.outdated,
            body: thread.body,
        };
        if let Some(file) = files.iter_mut().find(|f| f.path == thread.path) {
            file.issues.push(issue);
        } else {
            files.push(FileIssues {
                path: thread.path,
                content: String::new(),
                issues: vec![issue],
            });
        }
    }
    let mut readable = vec![];
    for mut file in files {
        // A deleted, renamed or binary file proves nothing. Leave it open.
        if let Ok(content) = target.file(&file.path).await {
            file.content = content;
            readable.push(file);
        }
    }
    let instructions = settings.config.instructions();
    let count = |s: &str| s.chars().count() / 4;
    let room = settings
        .config
        .llm
        .max_context_tokens
        .saturating_sub(count(instructions));
    let requests = requests(&readable, room, count);
    let step = (!requests.is_empty()).then(|| usage.open("earlier"));
    let usage = step.as_ref().unwrap_or(usage);
    let answers = stream::iter(requests)
        .map(|mut request| async move {
            instruct(&mut request.messages, instructions);
            let messages = request.messages.clone();
            let reply = settings.model.complete(messages, usage, Some(0.0), true);
            let fixed = reply.await.ok().and_then(|text| request.fixed(&text));
            if fixed.is_none() {
                usage.fail("no usable answer");
            }
            (request.id, fixed)
        })
        .buffered(settings.config.review.max_concurrent_chunks.max(1));
    let answers: Vec<_> = answers.collect().await;
    drop(step);
    let failed = answers.iter().filter(|(_, fixed)| fixed.is_none()).count();
    let fixed: BTreeSet<_> = answers
        .into_iter()
        .filter_map(|(id, fixed)| (fixed == Some(true)).then_some(id))
        .collect();
    let threads: Vec<_> = readable
        .iter()
        .flat_map(|file| file.issues.iter().map(move |issue| (file, issue)))
        .map(|(file, issue)| {
            json!({"path":file.path,"line":issue.line,"fixed":fixed.contains(&issue.id),
                "title":title(&issue.body)})
        })
        .collect();
    let mut resolved = 0;
    if shared.publish && !fixed.is_empty() {
        // The verdict only holds for the commit whose files were read.
        let latest = target.github.state(target.pr, target.token).await?;
        if latest.head.sha != target.sha || latest.state != "open" {
            return Err("pull request changed");
        }
        for id in &fixed {
            if target.resolve(id).await.is_ok() {
                resolved += 1;
            }
        }
        if resolved < fixed.len() {
            eprintln!(
                "Mithrandiff could not resolve {} of {} fixed threads on {}#{}",
                fixed.len() - resolved,
                fixed.len(),
                target.pr.repo,
                target.pr.number
            );
        }
    }
    let mut result =
        json!({"checked":checked,"fixed":fixed.len(),"resolved":resolved,"failed_requests":failed});
    if shared.local.is_some() {
        result["threads"] = json!(threads);
    }
    Ok(result)
}
