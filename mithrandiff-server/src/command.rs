//! Commands from pull request comments. Authorization fails closed.
use crate::{
    Result, Shared,
    delivery::severity,
    dispatch::Command,
    github::{Label, ReviewComment, Target, Thread, valid_name},
    rescore,
    settings::Settings,
    skips,
};
use mithrandiff_core::{
    confidence::Score,
    review::{Message, review_object, talk, without_excluded, without_thoughts},
    scheduler::PullRequest,
};
use regex::{Captures, Regex};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use std::sync::{Arc, LazyLock};
use tokio::sync::{mpsc, watch};

pub(crate) const PAUSE_LABEL: &str = "mithrandiff-paused";
/// Pull requests paused when the project was called Mira still have this one.
pub(crate) const OLD_PAUSE_LABEL: &str = "mira-paused";

#[derive(Debug, PartialEq)]
pub(crate) enum Verb {
    Review,
    ReviewRest,
    Help,
    Pause,
    Resume,
    Ask(String),
    Reject(Inline),
    Reply(Inline, String),
}

impl Verb {
    /// Never log the variant itself, which can quote a private comment.
    fn name(&self) -> &'static str {
        match self {
            Verb::Review => "review",
            Verb::ReviewRest => "review-rest",
            Verb::Help => "help",
            Verb::Pause => "pause",
            Verb::Resume => "resume",
            Verb::Ask(_) => "question",
            Verb::Reject(_) => "reject",
            Verb::Reply(..) => "thread reply",
        }
    }
}

/// A comment on a line of the diff.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Inline {
    pub comment: u64,
    pub parent: Option<u64>,
    pub path: String,
    pub line: u64,
    pub body: String,
    pub url: String,
}

/// Hidden in every comment Mithrandiff writes here. With a personal token they come
/// from a normal account, and their mentions must not trigger an answer.
pub(crate) const MARKER: &str = "<!-- mithrandiff:reply -->";
const OLD_MARKER: &str = "<!-- mira:reply -->";

/// Whether we wrote this comment.
pub(crate) fn is_reply(text: &str) -> bool {
    [MARKER, OLD_MARKER].iter().any(|m| text.contains(m))
}

// Capture whole handles, so `@mithrandiff-bot` never reads as `@mithrandiff` plus text.
static MENTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@([A-Za-z0-9_-]+)(?:\[bot\])?\s*").unwrap());
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"@([A-Za-z0-9_-]+)(?:\[bot\])?\s+(\w+)").unwrap());
static IGNORE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)@([a-z0-9_-]+)(?:\[bot\])?[ \t]+ignore\b").unwrap());

fn is_bot(names: &[&str], c: &Captures) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(&c[1]))
}

/// Whether a pull request description opts out of automatic reviews.
pub(crate) fn ignores(text: &str, names: &[&str]) -> bool {
    IGNORE.captures_iter(text).any(|c| is_bot(names, &c))
}

/// The text without the bot's handles, or None if it is not addressed.
pub(crate) fn addressed(text: &str, names: &[&str]) -> Option<String> {
    if is_reply(text) || !MENTION.captures_iter(text).any(|c| is_bot(names, &c)) {
        return None;
    }
    let rest = MENTION.replace_all(text, |c: &Captures| {
        if is_bot(names, c) {
            String::new()
        } else {
            c[0].to_owned()
        }
    });
    Some(rest.trim().to_owned())
}

/// The lowercased word right after the first mention.
fn command_word(text: &str, names: &[&str]) -> String {
    WORD.captures_iter(text)
        .find(|c| is_bot(names, c))
        .map(|c| c[2].to_lowercase())
        .unwrap_or_default()
}

const REJECT: [&str; 4] = ["reject", "dismiss", "resolve", "ignore"];

/// Whether a reply dismisses a finding, whatever the bot's name was then.
pub(crate) fn rejects(reply: &str) -> bool {
    WORD.captures_iter(reply)
        .any(|c| REJECT.contains(&&*c[2].to_lowercase()))
}

/// What a reply that tells us to dismiss a finding says after that word, on one line.
pub(crate) fn rejection(reply: &str, names: &[&str]) -> Option<String> {
    let mut mentions = WORD.captures_iter(reply);
    let word = mentions.find(|c| is_bot(names, c))?.get(2)?;
    if !REJECT.contains(&&*word.as_str().to_lowercase()) {
        return None;
    }
    let reason = reply[word.end()..].trim_start_matches([':', ',', '.', '-', ' ']);
    Some(reason.split_whitespace().collect::<Vec<_>>().join(" "))
}

pub(crate) fn parse_inline(inline: Inline, names: &[&str]) -> Option<Verb> {
    // With a personal token Mithrandiff's own findings look like a person's comment.
    if severity(&inline.body).is_some() {
        return None;
    }
    let text = addressed(&inline.body, names)?;
    match command_word(&inline.body, names).as_str() {
        word if REJECT.contains(&word) => Some(Verb::Reject(inline)),
        _ if text.is_empty() => None,
        _ => Some(Verb::Reply(inline, text)),
    }
}

pub(crate) fn parse(text: &str, names: &[&str]) -> Option<Verb> {
    let rest = addressed(text, names)?;
    // Pause and resume may appear mid-sentence. Other commands stand alone.
    match command_word(text, names).as_str() {
        "pause" => return Some(Verb::Pause),
        "resume" => return Some(Verb::Resume),
        _ => {}
    }
    match rest.to_lowercase().as_str() {
        "review" | "review this" | "review this pr" => Some(Verb::Review),
        "review-rest" | "review rest" | "rest" | "continue" => Some(Verb::ReviewRest),
        "help" | "?" | "commands" => Some(Verb::Help),
        "" => None,
        _ => Some(Verb::Ask(rest)),
    }
}

#[derive(Clone, Default, Deserialize)]
pub(crate) struct Actor {
    pub login: String,
    #[serde(default)]
    pub id: u64,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub avatar_url: String,
}

/// The deployment's `commands` section. Repository files cannot set it.
#[derive(Deserialize)]
#[serde(default)]
pub(crate) struct Access {
    allowed_users: Vec<String>,
    blocked_users: Vec<String>,
    allow_repo_write_access: bool,
    review: Override,
    review_rest: Override,
    help: Override,
    pause: Override,
    resume: Override,
    reject: Override,
    ask: Override,
}

/// `allowed_users` replaces the shared list. `blocked_users` adds to it.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Override {
    allowed_users: Option<Vec<String>>,
    blocked_users: Option<Vec<String>>,
}

impl Default for Access {
    fn default() -> Self {
        Self {
            allowed_users: vec![],
            blocked_users: vec![],
            allow_repo_write_access: true,
            review: Override::default(),
            review_rest: Override::default(),
            help: Override::default(),
            pause: Override::default(),
            resume: Override::default(),
            reject: Override::default(),
            ask: Override::default(),
        }
    }
}

impl Actor {
    fn is_in(&self, list: &[String]) -> bool {
        let id = self.id.to_string();
        list.iter().any(|name| {
            let name = name.trim();
            name.eq_ignore_ascii_case(&self.login) || (self.id != 0 && name == id)
        })
    }
}

impl Access {
    /// Whether this person must not make us ask the model.
    pub fn blocks(&self, actor: &Actor) -> bool {
        let own = self.ask.blocked_users.as_deref().unwrap_or_default();
        !valid_name(&actor.login) || actor.is_in(&self.blocked_users) || actor.is_in(own)
    }

    /// The configured answer, or None if repository write access decides.
    fn listed(&self, verb: &Verb, actor: &Actor) -> Option<bool> {
        let rule = match verb {
            Verb::Review => &self.review,
            Verb::ReviewRest => &self.review_rest,
            Verb::Help => &self.help,
            Verb::Pause => &self.pause,
            Verb::Resume => &self.resume,
            Verb::Reject(_) => &self.reject,
            Verb::Ask(_) | Verb::Reply(..) => &self.ask,
        };
        let matches = |list: &[String]| actor.is_in(list);
        if matches(&self.blocked_users) || rule.blocked_users.as_deref().is_some_and(matches) {
            Some(false)
        } else if matches(rule.allowed_users.as_ref().unwrap_or(&self.allowed_users)) {
            Some(true)
        } else if !self.allow_repo_write_access {
            Some(false)
        } else {
            None
        }
    }
}

fn help(shared: &Shared) -> String {
    let bot = &shared.bot;
    let rest = if shared.store.is_some() {
        format!(
            "| `@{bot} review-rest` | Review files that were skipped or failed. The author may use it after a failed review. Aliases: `rest`, `continue`. |\n"
        )
    } else {
        String::new()
    };
    let inline = if shared.github.is_forgejo() {
        "Resolve findings directly in Forgejo. Use the PR conversation for commands.\n\n".into()
    } else {
        format!(
            "On a finding, reply with `@{bot} reject` (aliases: `dismiss`, `resolve`, `ignore`) to \
        resolve the thread, or with `@{bot}` and any text to discuss it.\n\n"
        )
    };
    format!(
        "### Mithrandiff commands\n\n\
        Mention `@{bot}` in a PR comment followed by one of these verbs:\n\n\
        | Command | What it does |\n\
        |---|---|\n\
        | `@{bot} review` | Review the current commit. Works on paused PRs and retries failed reviews. |\n\
        {rest}\
        | `@{bot} pause` | Pause automatic reviews on this PR. Adds a `{PAUSE_LABEL}` label. |\n\
        | `@{bot} resume` | Resume automatic reviews from the next push. |\n\
        | `@{bot} help` | Show this message. Aliases: `?`, `commands`. |\n\
        | `@{bot} <anything else>` | Ask a question about the PR. |\n\n\
        {inline}\
        To skip a PR entirely, include `@{bot} ignore` in the PR body."
    )
}

pub(crate) async fn run(
    shared: Arc<Shared>,
    tx: mpsc::Sender<Command>,
    pr: PullRequest,
    installation: Option<u64>,
    order: (Verb, Actor),
    origin: skips::From,
    closing: watch::Receiver<()>,
) {
    let verb = &order.0;
    if let Err(reason) = execute(&shared, tx, &pr, installation, &order, origin, closing).await {
        eprintln!(
            "Mithrandiff {} command failed for {}#{}: {reason}",
            verb.name(),
            pr.repo,
            pr.number
        );
    }
}

async fn allowed(shared: &Shared, target: &Target<'_>, verb: &Verb, actor: &Actor) -> Result<bool> {
    match shared.access.listed(verb, actor) {
        Some(answer) => Ok(answer),
        None => {
            target
                .github
                .can_write(&target.pr.repo, &actor.login, target.token)
                .await
        }
    }
}

/// Whether this is the author of a pull request whose last review failed halfway. Without
/// write access, they could otherwise only push again. A pause still holds.
async fn may_finish(shared: &Shared, target: &Target<'_>, actor: &Actor) -> Result<bool> {
    let listed = shared.access.listed(&Verb::ReviewRest, actor);
    let Some(store) = shared.store.as_ref().filter(|_| listed.is_none()) else {
        return Ok(false);
    };
    let state = target.github.state(target.pr, target.token).await?;
    // Only of this commit, as nobody asked for a review of a later one.
    if !store.review_failed(target.pr, &state.head.sha).await? {
        return Ok(false);
    }
    let author = state
        .user
        .is_some_and(|author| author.login.eq_ignore_ascii_case(&actor.login));
    let paused = |label: &Label| [PAUSE_LABEL, OLD_PAUSE_LABEL].contains(&&*label.name);
    Ok(author && !state.labels.iter().any(paused))
}

/// Whether this person may close a finding.
pub(crate) async fn may_reject(
    shared: &Shared,
    target: &Target<'_>,
    actor: &Actor,
) -> Result<bool> {
    let reject = Verb::Reject(Inline::default());
    allowed(shared, target, &reject, actor).await
}

async fn execute(
    shared: &Shared,
    tx: mpsc::Sender<Command>,
    pr: &PullRequest,
    installation: Option<u64>,
    (verb, actor): &(Verb, Actor),
    origin: skips::From,
    closing: watch::Receiver<()>,
) -> Result<()> {
    if !valid_name(&actor.login) {
        return Err("invalid user");
    }
    let github = &shared.github;
    let token = github.token(installation).await?;
    let target = Target {
        github,
        pr,
        token: &token,
        sha: "",
    };
    let may = allowed(shared, &target, verb, actor).await?;
    let finishes = !may && *verb == Verb::ReviewRest && may_finish(shared, &target, actor).await?;
    if !may && !finishes {
        if matches!(verb, Verb::Review | Verb::ReviewRest) {
            skips::record(&origin, skips::DENIED);
        }
        return Err("user not allowed");
    }
    let bot = &shared.bot;
    let login = &actor.login;
    let reply = match verb {
        Verb::Review => {
            return tx
                .send(Command::Review(
                    pr.clone(),
                    installation,
                    (true, false),
                    origin,
                ))
                .await
                .map_err(|_| "server is stopping");
        }
        Verb::ReviewRest => {
            let store = shared
                .store
                .as_ref()
                .ok_or("review-rest needs a database")?;
            let progress = store.progress(pr).await?;
            if progress.as_ref().is_some_and(|p| !p.remaining.is_empty()) {
                return tx
                    .send(Command::Review(
                        pr.clone(),
                        installation,
                        (may, true),
                        origin,
                    ))
                    .await
                    .map_err(|_| "server is stopping");
            }
            skips::record(&origin, skips::NO_REMAINING);
            if !shared.publish {
                return Err("no files left to review");
            }
            if progress.is_some() {
                format!(
                    "> @{login}: nothing left to review — every file in this PR has already been covered. 🎉"
                )
            } else {
                format!(
                    "> @{login}: no earlier review of this PR is on record. Comment `@{bot} review` to start one."
                )
            }
        }
        Verb::Help => help(shared),
        Verb::Pause => {
            if github.is_forgejo() {
                target.forgejo_label(PAUSE_LABEL, true).await?;
            } else {
                target
                    .issue(Method::POST, "labels", &json!({"labels":[PAUSE_LABEL]}))
                    .await?;
            }
            format!(
                "Automatic reviews paused. You can still request a manual review by commenting `@{bot} review`."
            )
        }
        Verb::Resume => {
            for label in [PAUSE_LABEL, OLD_PAUSE_LABEL] {
                if github.is_forgejo() {
                    target.forgejo_label(label, false).await?;
                    continue;
                }
                let label = format!("labels/{label}");
                target.issue(Method::DELETE, &label, &json!({})).await?;
            }
            "Automatic reviews resumed.".into()
        }
        Verb::Ask(question) => {
            let state = github.state(pr, &token).await?;
            let settings = shared.settings(&pr.repo).await;
            let diff = github.diff(pr, &token).await?;
            let diff = without_excluded(&diff, settings.excluded()?)?;
            let messages = talk::question(
                question,
                &diff,
                &state.title,
                state.body.as_deref().unwrap_or_default(),
                settings.config.instructions(),
                room(&settings),
            )?;
            let answer = complete(
                shared,
                &settings,
                (pr, "answer"),
                messages,
                None,
                false,
                closing,
            )
            .await?;
            let answer = without_thoughts(&answer)
                .filter(|s| !s.is_empty())
                .ok_or("empty model answer")?;
            let quoted = question.lines().collect::<Vec<_>>().join("\n> ");
            // GitHub rejects bodies over 65,536 characters.
            let quoted: String = quoted.chars().take(5_000).collect();
            let answer: String = answer.chars().take(50_000).collect();
            format!("> @{login} asked: {quoted}\n\n{answer}")
        }
        Verb::Reject(inline) => {
            log_reply(shared, pr, actor, inline).await;
            match dismiss(&target, inline).await {
                Ok(thread) => {
                    let learned = learn(shared, pr, &inline.url, &thread, actor).await;
                    let done = match rescore(shared, &target, &thread).await {
                        Some(score) => format!("Dismissed. The merge score is now {score}/5."),
                        None if shared.settings(&pr.repo).await.walkthrough => {
                            "Dismissed. The next review will update the merge score.".into()
                        }
                        None => "Dismissed.".into(),
                    };
                    let parent = inline.parent.unwrap_or(inline.comment);
                    respond(&target, parent, &done).await?;
                    return learned;
                }
                Err(reason) => {
                    let sorry = "Sorry, I couldn't dismiss this suggestion. Please try again or resolve the thread manually.";
                    target
                        .issue(Method::POST, "comments", &json!({"body":signed(sorry)}))
                        .await?;
                    return Err(reason);
                }
            }
        }
        Verb::Reply(inline, text) => {
            return discuss(shared, &target, actor, inline, text, closing).await;
        }
    };
    target
        .issue(Method::POST, "comments", &json!({"body":signed(&reply)}))
        .await
}

fn signed(text: &str) -> String {
    format!("{text}\n\n{MARKER}")
}

/// Prompt size in characters, with the same reserve as the review chunks.
pub(crate) fn room(settings: &Settings) -> usize {
    settings.config.llm.max_context_tokens.saturating_sub(2000) * 4
}

/// Wait for a turn and the reply, but never hold up a shutdown.
pub(crate) async fn complete(
    shared: &Shared,
    settings: &Settings,
    (pr, kind): (&PullRequest, &'static str),
    messages: Vec<Message>,
    temperature: Option<f64>,
    json_mode: bool,
    mut closing: watch::Receiver<()>,
) -> Result<String> {
    let work = shared.board.pull_request(kind, pr);
    let waiting = work.usage.open("waiting");
    tokio::select! {
        biased;
        _ = closing.changed() => Err("server is stopping"),
        reply = async {
            let _turn = shared.answering.acquire().await;
            drop(waiting);
            let usage = work.usage.open(kind);
            settings.model.clone().urgent().complete(messages, &usage, temperature, json_mode).await
        } => reply.map_err(|_| "model request failed"),
    }
}

/// The open thread this comment started, if it is one of Mithrandiff's findings.
async fn find(target: &Target<'_>, root: &ReviewComment) -> Result<Option<Thread>> {
    Ok(target
        .threads()
        .await?
        .into_iter()
        .find(|t| t.root == root.node_id && severity(&t.body).is_some()))
}

async fn dismiss(target: &Target<'_>, inline: &Inline) -> Result<Thread> {
    let root = target
        .review_comment(inline.parent.ok_or("not a reply to a finding")?)
        .await?;
    let thread = find(target, &root)
        .await?
        .ok_or("thread is resolved or not Mithrandiff's")?;
    target.resolve(&thread.id).await?;
    Ok(thread)
}

/// The timeline is informational, so a failure only gets logged.
async fn log_reply(shared: &Shared, pr: &PullRequest, actor: &Actor, inline: &Inline) {
    if let Some(store) = &shared.store
        && let Err(reason) = store.reply(pr, actor, inline).await
    {
        eprintln!(
            "Mithrandiff reply not recorded for {}#{}: {reason}",
            pr.repo, pr.number
        );
    }
}

async fn rescore(shared: &Shared, target: &Target<'_>, thread: &Thread) -> Option<Score> {
    let updated = rescore::update(shared, target, thread).await;
    updated.unwrap_or_else(|reason| {
        eprintln!(
            "Mithrandiff score not updated for {}#{}: {reason}",
            target.pr.repo, target.pr.number
        );
        None
    })
}

/// Answer in a thread. GitHub only takes the comment that opened it.
pub(crate) async fn respond(target: &Target<'_>, root: u64, text: &str) -> Result<()> {
    let slug = format!("comments/{root}/replies");
    match target.post(&slug, &json!({"body":signed(text)})).await {
        Some(200..=299) => Ok(()),
        Some(_) => Err("GitHub write rejected"),
        None => Err("GitHub write unconfirmed"),
    }
}

pub(crate) async fn learn(
    shared: &Shared,
    pr: &PullRequest,
    url: &str,
    thread: &Thread,
    actor: &Actor,
) -> Result<()> {
    match &shared.store {
        Some(store) => store.rejected(pr, url, thread, &actor.login).await,
        None => Ok(()),
    }
}

/// Answer a comment on a line. Conceding a finding also resolves it.
async fn discuss(
    shared: &Shared,
    target: &Target<'_>,
    actor: &Actor,
    inline: &Inline,
    text: &str,
    closing: watch::Receiver<()>,
) -> Result<()> {
    log_reply(shared, target.pr, actor, inline).await;
    let root = match inline.parent {
        Some(id) => target.review_comment(id).await?,
        None => ReviewComment::default(),
    };
    let finding: String = root.body.chars().take(1500).collect();
    let settings = shared.settings(&target.pr.repo).await;
    let instructions = settings.config.instructions();
    if text.chars().count() + instructions.chars().count() + 5000 > room(&settings) {
        return Err("comment does not fit the model context");
    }
    let messages = talk::thread_reply(text, &finding, instructions)?;
    let raw = complete(
        shared,
        &settings,
        (target.pr, "answer"),
        messages,
        Some(0.0),
        true,
        closing,
    )
    .await?;
    let data = review_object(&raw).ok_or("invalid model answer")?;
    let reply = data["reply"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("empty model answer")?;
    let reply: String = reply.chars().take(5_000).collect();
    respond(target, inline.parent.unwrap_or(inline.comment), &reply).await?;
    let disagrees = data["intent"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("disagreement"));
    // This has the effect of a reject, so it needs the same permission.
    if !disagrees || inline.parent.is_none() || !may_reject(shared, target, actor).await? {
        return Ok(());
    }
    if let Some(thread) = find(target, &root).await? {
        target.resolve(&thread.id).await?;
        learn(shared, target.pr, &inline.url, &thread, actor).await?;
        rescore(shared, target, &thread).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_need_a_whole_handle() {
        let names = ["mithrandiff", "mithrandiff-bot"];
        for (text, want) in [
            ("@mithrandiff review", Some(Verb::Review)),
            ("@Mithrandiff-Bot  Review this PR\n", Some(Verb::Review)),
            ("@mithrandiff-bot[bot] review", Some(Verb::Review)),
            ("review @mithrandiff", Some(Verb::Review)),
            ("@mithrandiff ?", Some(Verb::Help)),
            ("@mithrandiff review-rest", Some(Verb::ReviewRest)),
            ("@mithrandiff-bot continue", Some(Verb::ReviewRest)),
            ("hey @mithrandiff pause for now", Some(Verb::Pause)),
            ("cc @dev, @mithrandiff resume", Some(Verb::Resume)),
            ("@mithrandiffs review", None),
            ("@mithrandiff-other pause", None),
            ("review", None),
            (
                "@mithrandiff why is this unsafe?",
                Some(Verb::Ask("why is this unsafe?".into())),
            ),
            ("Comment `@mithrandiff review`. <!-- mira:reply -->", None),
            ("`@mithrandiff why`\n<!-- mithrandiff:reply -->", None),
            ("@mithrandiff", None),
        ] {
            assert_eq!(parse(text, &names), want, "{text}");
        }
        assert!(ignores("Draft. @MITHRANDIFF ignore", &names));
        assert!(!ignores("@mithrandiff\nignore whitespace", &names));
        assert!(!ignores("@mithrandiffs ignore", &names));
    }

    #[test]
    fn deny_lists_win_and_overrides_replace_the_allowlist() {
        let access: Access = yaml_serde::from_str(
            "{allowed_users: [Ann, '42'], blocked_users: [eve], pause: {allowed_users: [eve, bob]}, help: {blocked_users: [ann]}}",
        )
        .unwrap();
        let user = |login: &str, id| Actor {
            login: login.into(),
            id,
            kind: "User".into(),
            avatar_url: String::new(),
        };
        assert_eq!(access.listed(&Verb::Review, &user("ann", 1)), Some(true));
        assert_eq!(access.listed(&Verb::Review, &user("x", 42)), Some(true));
        assert_eq!(access.listed(&Verb::Help, &user("ann", 1)), Some(false));
        assert_eq!(access.listed(&Verb::Pause, &user("ann", 1)), None);
        assert_eq!(access.listed(&Verb::Pause, &user("Eve", 1)), Some(false));
        let closed: Access = yaml_serde::from_str("allow_repo_write_access: false").unwrap();
        assert_eq!(closed.listed(&Verb::Review, &user("ann", 1)), Some(false));
    }
}
