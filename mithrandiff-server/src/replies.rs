//! Take into account what people wrote under our findings without addressing us.
//! Runs before the review, so that a finding somebody refuted no longer counts.
use crate::{
    Result, Shared,
    command::{addressed, learn, may_reject, respond},
    delivery::severity,
    github::{State, Target, Thread},
    progress::Usage,
    settings::Settings,
    tools::Tools,
};
use futures_util::{StreamExt, stream};
use mithrandiff_core::review::{
    Plan,
    talk::{Judgement, explained, judgement},
};

/// Each takes a conversation of its own with the model.
const MOST: usize = 10;

pub(crate) async fn run(
    shared: &Shared,
    settings: &Settings,
    target: &Target<'_>,
    (plan, tools): (&Plan, Option<&Tools<'_>>),
    state: &State,
    usage: &Usage,
) -> Result<()> {
    let mut threads = target.threads().await?;
    // Code under an outdated one changed, and it does not lower the score.
    threads.retain(|t| !t.outdated && !t.id.is_empty() && severity(&t.body).is_some());
    let mut waiting = vec![];
    for mut thread in threads {
        let mut replies = vec![];
        for (actor, text) in std::mem::take(&mut thread.replies) {
            let names = shared.names(&text).await;
            // Those that address us were answered when they came.
            if addressed(&text, &names).is_none() && !shared.access.blocks(&actor) {
                replies.push((actor, text));
            }
        }
        if !replies.is_empty() {
            waiting.push((thread, replies));
        }
    }
    waiting.truncate(MOST);
    if waiting.is_empty() {
        return Ok(());
    }
    let step = usage.open("replies");
    let usage = &step;
    let judged = stream::iter(waiting)
        .map(|(thread, replies)| async move {
            let texts: Vec<_> = replies.iter().map(|(_, text)| text.as_str()).collect();
            let messages = explained(
                &thread.body,
                (&thread.path, thread.line),
                &texts,
                &plan.patch(&thread.path),
                settings.config.instructions(),
            );
            let answer = settings.model.examine(messages, tools, false, usage).await;
            let answer = answer.and_then(|raw| judgement(&raw).ok_or("no usable answer".into()));
            match answer {
                Ok((verdict, words)) => Some((thread, replies, verdict, words)),
                Err(reason) => {
                    usage.fail(&reason);
                    None
                }
            }
        })
        .buffered(settings.config.review.max_concurrent_chunks.max(1));
    let judged: Vec<_> = judged.collect().await;
    drop(step);
    let judged: Vec<_> = judged.into_iter().flatten().collect();
    if judged.is_empty() {
        return Ok(());
    }
    // The verdicts only hold for the commit that was read.
    let latest = target.github.state(target.pr, target.token).await?;
    if latest.head.sha != target.sha || latest.state != "open" {
        return Err("pull request changed");
    }
    for (thread, replies, verdict, words) in judged {
        let result = answer(shared, target, state, &thread, &replies, verdict, &words).await;
        if let Err(reason) = result {
            eprintln!(
                "Mithrandiff reply not handled for {}#{}: {reason}",
                target.pr.repo, target.pr.number
            );
        }
    }
    Ok(())
}

async fn answer(
    shared: &Shared,
    target: &Target<'_>,
    state: &State,
    thread: &Thread,
    replies: &[(crate::command::Actor, String)],
    verdict: Judgement,
    words: &str,
) -> Result<()> {
    if verdict == Judgement::Nothing {
        return Ok(());
    }
    // Whoever may not reject a finding must not get there by persuading the model.
    let mut trusted = verdict == Judgement::Accepted;
    for (actor, _) in replies {
        trusted = trusted && may_reject(shared, target, actor).await?;
    }
    let mut text = words.to_owned();
    if verdict == Judgement::Accepted && !trusted {
        let bot = &shared.bot;
        text += &format!("\n\nA maintainer can close this thread with `@{bot} reject`.");
    }
    respond(target, thread.comment, &text).await?;
    if trusted && let Some((actor, _)) = replies.last() {
        target.resolve(&thread.id).await?;
        learn(shared, target.pr, &state.html_url, thread, actor).await?;
    }
    Ok(())
}
