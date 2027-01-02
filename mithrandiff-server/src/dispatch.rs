//! Serialize webhook decisions and worker completions. A cancellation is only
//! a request to stop. Capacity is returned when JoinSet confirms cleanup.
use crate::{
    Result, Shared, analysis, command, context,
    delivery::{self, Check, Delivery, Receipt, Review},
    fetch::Snapshot,
    github::{State, Target, Thread},
    indexing::Job as Indexing,
    installs::{self, Change},
    learn, links, local,
    model::Report,
    notices,
    progress::{Usage, Work},
    push::{self, Push, Update},
    replies, rescore, resolve,
    settings::Settings,
    shutdown_signal, skips,
    store::{Record, Store},
    tools::{Source, Tools},
    vulnerabilities,
    walkthrough::{self, Mode},
    webhook::Trigger,
};
use mithrandiff_core::{
    review::{
        Earlier, Plan, Since, cap, lines_changed, release_notes, summarize, without_thoughts,
    },
    scheduler::{Action, Event, PullRequest, RunId, Scheduler},
    technology::{Projects, has_projects},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::{Id, JoinHandle, JoinSet},
};

pub(crate) enum Command {
    Delivery(Box<Trigger>, oneshot::Sender<&'static str>),
    Head(RunId, String),
    /// A review that somebody asked for and that already passed authorization.
    /// The flags are the ones of [`Job`]: whether it is manual, and only for the rest.
    Review(PullRequest, Option<u64>, (bool, bool), skips::From),
    Index(Box<Push>, skips::From),
    /// An admin asked to index this repository.
    Update(Box<Update>, Arc<Indexing>),
    /// An admin asked to analyze this repository.
    Analyze(Box<analysis::Request>, Arc<Indexing>),
    Installed(Change),
}

#[derive(Clone, Default)]
struct Job {
    installation: Option<u64>,
    /// Manual reviews bypass the automatic review filters and the pause label.
    manual: bool,
    /// Review only the files earlier reviews left out. Unless it is manual, the author
    /// asked, and part of the last review of this commit must have failed.
    rest: bool,
    origin: skips::From,
    /// What the dashboard shows of it, from the moment it waits.
    work: Option<Arc<Work>>,
    waiting: Option<Usage>,
}

/// The check of a waiting review and its commit, once GitHub confirmed it.
type Queued = Option<(u64, String)>;

struct Worker {
    pr: PullRequest,
    run: RunId,
    stop: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
struct Deliveries {
    ids: HashSet<String>,
    order: VecDeque<(Instant, String)>,
}

impl Deliveries {
    fn duplicate(&mut self, id: String) -> bool {
        if id.is_empty() {
            return false;
        }
        let now = Instant::now();
        while self
            .order
            .front()
            .is_some_and(|(when, _)| now.duration_since(*when) >= Duration::from_secs(3600))
        {
            self.ids.remove(&self.order.pop_front().unwrap().1);
        }
        if !self.ids.insert(id.clone()) {
            return true;
        }
        self.order.push_back((now, id));
        if self.order.len() > 10_000 {
            self.ids.remove(&self.order.pop_front().unwrap().1);
        }
        false
    }
}

struct Dispatcher {
    shared: Arc<Shared>,
    tx: mpsc::Sender<Command>,
    scheduler: Scheduler,
    limit: usize,
    seen: Deliveries,
    pending: HashMap<PullRequest, Job>,
    /// Checks of pending reviews. The review takes it over.
    queued: HashMap<PullRequest, JoinHandle<Queued>>,
    workers: HashMap<Id, Worker>,
    tasks: JoinSet<Result<Value>>,
    /// Dropped on shutdown to interrupt model calls made for comments.
    alive: watch::Sender<()>,
}

impl Dispatcher {
    /// Shares the review tasks' set so shutdown waits for its writes.
    fn background<F: Future<Output = ()> + Send + 'static>(
        &mut self,
        work: impl FnOnce(Arc<Shared>, watch::Receiver<()>) -> F,
    ) {
        let work = work(self.shared.clone(), self.alive.subscribe());
        self.tasks.spawn(async {
            work.await;
            Ok(Value::Null)
        });
    }

    /// Show on the pull request that its review is waiting. Without a commit,
    /// this looks up the latest.
    /// shortcut: `review-rest` gets none. It may have nothing left to do once it
    /// starts, and closing its check would hide the result of the last review.
    fn announce(&mut self, pr: &PullRequest, sha: Option<String>) {
        // It only waits for its own earlier run to stop, and starts right after.
        if self.pending.len() == 1 && self.workers.values().any(|w| w.pr == *pr) {
            return;
        }
        let waiting = self.pending.get(pr).filter(|job| !job.rest);
        let Some(job) = waiting.filter(|_| self.shared.publish) else {
            return;
        };
        let work = announce(
            self.shared.clone(),
            pr.clone(),
            job.installation,
            sha,
            self.queued.remove(pr),
        );
        self.queued.insert(pr.clone(), tokio::spawn(work));
    }

    /// Close the check of a review that will not start.
    fn withdraw(&mut self, pr: PullRequest, installation: Option<u64>) {
        let Some(queued) = self.queued.remove(&pr) else {
            return;
        };
        self.background(|shared, _| async move {
            let queued = queued.await.ok().flatten();
            close(&shared, &pr, installation, queued, Check::cancelled()).await;
        });
    }

    fn delivery(&mut self, trigger: Trigger) -> &'static str {
        if self.seen.duplicate(trigger.delivery) {
            return "ignored";
        }
        if trigger.limit != self.limit {
            self.limit = trigger.limit;
            self.apply(Event::Resize { limit: self.limit }, Job::default());
        }
        let pr = trigger.pr;
        if let Some(order) = trigger.command {
            let (tx, installation) = (self.tx.clone(), trigger.installation);
            self.background(|shared, alive| {
                command::run(shared, tx, pr, installation, order, trigger.origin, alive)
            });
            return "processing";
        }
        if trigger.closed {
            self.apply(Event::Closed { pr: pr.clone() }, Job::default());
            if let Some(merge) = trigger.lesson {
                let installation = trigger.installation;
                self.background(|shared, alive| learn::run(shared, pr, installation, merge, alive));
            }
            return "processing";
        }
        if let Some(sha) = trigger.push {
            self.apply(
                Event::Push {
                    pr: pr.clone(),
                    sha: sha.clone(),
                },
                Job::default(),
            );
            self.announce(&pr, Some(sha));
        }
        if let Some(reason) = trigger.skip {
            return if reason == skips::PAUSED {
                "paused"
            } else {
                "ignored"
            };
        }
        let job = Job {
            installation: trigger.installation,
            manual: false,
            rest: false,
            origin: trigger.origin,
            ..Job::default()
        };
        self.apply(Event::Request { pr }, job);
        "processing"
    }

    fn apply(&mut self, event: Event, job: Job) {
        for action in self.scheduler.apply(event) {
            match action {
                Action::Start { pr, run } => {
                    let job = self.pending.remove(&pr).unwrap_or_else(|| job.clone());
                    let queued = self.queued.remove(&pr);
                    let (stop, cancelled) = oneshot::channel();
                    let task = self.tasks.spawn(review(
                        self.shared.clone(),
                        self.tx.clone(),
                        pr.clone(),
                        run,
                        job,
                        queued,
                        cancelled,
                    ));
                    self.workers.insert(
                        task.id(),
                        Worker {
                            pr,
                            run,
                            stop: Some(stop),
                        },
                    );
                }
                Action::Queue { pr } => {
                    let mut job = job.clone();
                    let work = self.shared.board.pull_request("review", &pr);
                    job.waiting = Some(work.usage.open("waiting"));
                    job.work = Some(work);
                    self.pending.insert(pr.clone(), job);
                    self.announce(&pr, None);
                }
                Action::DropClosed { pr } => {
                    if let Some(waiting) = self.pending.remove(&pr) {
                        skips::record(&waiting.origin, skips::CLOSED);
                        self.withdraw(pr, waiting.installation);
                    }
                }
                Action::Cancel { run } => {
                    if let Some(worker) = self.workers.values_mut().find(|worker| worker.run == run)
                        && let Some(stop) = worker.stop.take()
                    {
                        let _ = stop.send(());
                    }
                }
                Action::Duplicate { pr } => {
                    skips::record(&job.origin, skips::BUSY);
                    // Widen the waiting request until it covers both.
                    if let Some(waiting) = self.pending.get_mut(&pr) {
                        waiting.manual |= job.manual;
                        waiting.rest &= job.rest;
                    }
                    if !self.queued.contains_key(&pr) {
                        self.announce(&pr, None);
                    }
                }
            }
        }
    }

    fn finished(&mut self, id: Id, result: Result<Value>) {
        let Some(worker) = self.workers.remove(&id) else {
            return;
        };
        if worker.stop.is_some() {
            let result = result.unwrap_or_else(|reason| json!({"status":"failed","reason":reason}));
            if result["status"] == "failed" {
                let reason = result["reason"].as_str().unwrap_or_default();
                notices::failed(&self.shared, &worker.pr, reason);
            }
            let record = json!({"pr":worker.pr,"run":worker.run,"result":result});
            if writeln!(std::io::stdout().lock(), "{record}").is_err() {
                eprintln!("Could not write review result");
            }
        }
        self.apply(Event::Finished { run: worker.run }, Job::default());
    }
}

pub(crate) async fn serve(
    shared: Arc<Shared>,
    mut rx: mpsc::Receiver<Command>,
    stop: oneshot::Receiver<()>,
) {
    let limit = shared.settings("").await.limit;
    let mut dispatcher = Dispatcher {
        scheduler: Scheduler::new(limit),
        limit,
        tx: shared.tx.clone(),
        shared,
        seen: Deliveries::default(),
        pending: HashMap::new(),
        queued: HashMap::new(),
        workers: HashMap::new(),
        tasks: JoinSet::new(),
        alive: watch::channel(()).0,
    };
    // Read before any new review starts, so these are all from an earlier process.
    if let Some(store) = dispatcher
        .shared
        .store
        .as_ref()
        .filter(|_| dispatcher.shared.publish)
    {
        match store.open_checks().await {
            Ok(checks) if checks.is_empty() => {}
            Ok(checks) => dispatcher.background(|shared, alive| sweep(shared, checks, alive)),
            Err(reason) => eprintln!("Mithrandiff leftover checks not loaded: {reason}"),
        }
    }
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _=&mut stop=>break,
            Some(command)=rx.recv()=>match command{
                Command::Delivery(trigger,respond)=>{let _=respond.send(dispatcher.delivery(*trigger));}
                Command::Head(run,sha)=>dispatcher.apply(Event::Head{run,sha},Job::default()),
                Command::Review(pr,installation,(manual,rest),origin)=>dispatcher.apply(Event::Request{pr},Job{installation,manual,rest,origin,..Job::default()}),
                Command::Index(push,origin)=>dispatcher.background(|shared,alive|push::run(shared,*push,origin,alive)),
                Command::Update(update,job)=>dispatcher.background(|shared,alive|push::index(shared,*update,job,alive)),
                Command::Analyze(request,job)=>dispatcher.background(|shared,alive|analysis::run(shared,*request,job,alive)),
                Command::Installed(change)=>dispatcher.background(|shared,alive|installs::run(shared,change,alive)),
            },
            Some(joined)=dispatcher.tasks.join_next_with_id(),if !dispatcher.tasks.is_empty()=>match joined{
                Ok((id,result))=>dispatcher.finished(id,result),
                Err(e)=>dispatcher.finished(e.id(),Err("worker stopped unexpectedly")),
            },
        }
    }
    // Stop taking work, but let workers close any check already created.
    rx.close();
    dispatcher.workers.clear();
    for (pr, job) in std::mem::take(&mut dispatcher.pending) {
        dispatcher.withdraw(pr, job.installation);
    }
    drop(dispatcher.alive);
    while dispatcher.tasks.join_next().await.is_some() {}
}

/// One review from the command line. Interrupting it closes its check.
pub(crate) async fn once(shared: Arc<Shared>, pr: PullRequest) -> Result<Value> {
    let (stop, cancelled) = oneshot::channel();
    tokio::spawn(async {
        shutdown_signal().await;
        let _ = stop.send(());
    });
    let job = Job {
        manual: true,
        ..Job::default()
    };
    let tx = shared.tx.clone();
    review(shared, tx, pr, RunId::default(), job, None, cancelled).await
}

/// Close the checks a killed server left open, or could not finish.
async fn sweep(
    shared: Arc<Shared>,
    checks: Vec<(PullRequest, Option<u64>, (u64, String))>,
    alive: watch::Receiver<()>,
) {
    for (pr, installation, (id, sha)) in checks {
        if alive.has_changed().is_err() {
            return; // Shutting down. The next start does the rest.
        }
        let github = &shared.github;
        let unfinished = async {
            let token = github.token(installation).await?;
            let target = Target {
                github,
                pr: &pr,
                token: &token,
                sha: &sha,
            };
            target.unfinished(id).await
        };
        match unfinished.await {
            Ok(true) => {
                let left = Some((id, sha));
                close(&shared, &pr, installation, left, Check::cancelled()).await;
            }
            // GitHub got the result, but its reply was lost.
            Ok(false) => forget(&shared, &pr, (id, &sha)).await,
            Err(reason) => eprintln!(
                "Mithrandiff leftover check not read for {}#{}: {reason}",
                pr.repo, pr.number
            ),
        }
    }
}

/// Where to remember open checks. The command line does not, as a server that
/// starts in the meantime would close them.
fn ledger(shared: &Shared) -> Option<&Store> {
    shared.store.as_ref().filter(|_| shared.local.is_none())
}

async fn remember(
    shared: &Shared,
    pr: &PullRequest,
    installation: Option<u64>,
    check: (u64, &str),
) {
    if let Some(store) = ledger(shared)
        && let Err(reason) = store.check_opened(pr, installation, check).await
    {
        eprintln!(
            "Mithrandiff open check not saved for {}#{}: {reason}",
            pr.repo, pr.number
        );
    }
}

async fn forget(shared: &Shared, pr: &PullRequest, check: (u64, &str)) {
    if let Some(store) = ledger(shared)
        && let Err(reason) = store.check_closed(pr, check).await
    {
        eprintln!(
            "Mithrandiff finished check not saved for {}#{}: {reason}",
            pr.repo, pr.number
        );
    }
}

/// Create the check of a waiting review, or move it to a new commit.
async fn announce(
    shared: Arc<Shared>,
    pr: PullRequest,
    installation: Option<u64>,
    sha: Option<String>,
    earlier: Option<JoinHandle<Queued>>,
) -> Queued {
    let earlier = settle(earlier).await;
    let github = &shared.github;
    let Ok(token) = github.token(installation).await else {
        return earlier;
    };
    let sha = match sha {
        Some(sha) => sha,
        None => match github.state(&pr, &token).await {
            Ok(state) => state.head.sha,
            Err(_) => return earlier,
        },
    };
    if earlier.as_ref().is_some_and(|(_, old)| *old == sha) {
        return earlier;
    }
    let target = Target {
        github,
        pr: &pr,
        token: &token,
        sha: &sha,
    };
    let created = target.queue().await;
    close(&shared, &pr, installation, earlier, Check::cancelled()).await;
    match created {
        Ok(id) => {
            remember(&shared, &pr, installation, (id, &sha)).await;
            Some((id, sha))
        }
        Err(reason) => {
            eprintln!(
                "Mithrandiff queued check unavailable for {}#{}: {reason}",
                pr.repo, pr.number
            );
            None
        }
    }
}

async fn settle(queued: Option<JoinHandle<Queued>>) -> Queued {
    queued?.await.ok()?
}

/// Finish a check that no review will use.
async fn close(
    shared: &Shared,
    pr: &PullRequest,
    installation: Option<u64>,
    queued: Queued,
    check: Check,
) {
    let Some((id, sha)) = queued else { return };
    if let Err(reason) = finish(shared, pr, installation, (id, &sha), &check).await {
        eprintln!(
            "Mithrandiff queued check not closed for {}#{}: {reason}",
            pr.repo, pr.number
        );
    }
}

/// Finish a check, and stop remembering it once GitHub confirms.
async fn finish(
    shared: &Shared,
    pr: &PullRequest,
    installation: Option<u64>,
    (id, sha): (u64, &str),
    check: &Check,
) -> Result<()> {
    let github = &shared.github;
    let token = github.token(installation).await?;
    let target = Target {
        github,
        pr,
        token: &token,
        sha,
    };
    target
        .finish(id, check.conclusion, &check.title, &check.summary)
        .await?;
    forget(shared, pr, (id, sha)).await;
    Ok(())
}

async fn eligible(
    shared: &Shared,
    settings: &Settings,
    pr: &PullRequest,
    state: &State,
    manual: bool,
) -> bool {
    if !shared.any_state() && (state.merged || state.state != "open") {
        return false;
    }
    let body = state.body.as_deref();
    manual
        || settings
            .policy
            .skip(
                &pr.repo,
                &state.base,
                body,
                &state.labels,
                &shared.names(body.unwrap_or_default()).await,
            )
            .is_none()
}

async fn review(
    shared: Arc<Shared>,
    tx: mpsc::Sender<Command>,
    pr: PullRequest,
    run: RunId,
    mut job: Job,
    queued: Option<JoinHandle<Queued>>,
    cancelled: oneshot::Receiver<()>,
) -> Result<Value> {
    let installation = job.installation;
    drop(job.waiting.take());
    let work = job.work.take();
    let work = work.unwrap_or_else(|| shared.board.pull_request("review", &pr));
    // Like starting a check, this must not be interrupted.
    let mut queued = settle(queued).await;
    let result = perform(
        shared.clone(),
        tx,
        pr.clone(),
        run,
        (job, &work),
        &mut queued,
        cancelled,
    )
    .await;
    // It is still here if the review did not start, or found another commit.
    let check = match &result {
        Ok(_) => Check::cancelled(),
        Err(_) => Check::failed(),
    };
    close(&shared, &pr, installation, queued, check).await;
    let (status, error) = match &result {
        Ok(output) => (
            output["status"].as_str().unwrap_or_default(),
            output["reason"].as_str().unwrap_or_default(),
        ),
        Err(reason) => ("failed", *reason),
    };
    // Nothing happened if it was skipped before the review.
    if let Some(store) = shared.store.as_ref().filter(|_| shared.publish)
        && (status != "skipped" || work.review.get().is_some())
        && let Err(reason) = store.save_run(&pr, &work, status, error).await
    {
        eprintln!(
            "Mithrandiff review steps not saved for {}#{}: {reason}",
            pr.repo, pr.number
        );
    }
    result
}

async fn perform(
    shared: Arc<Shared>,
    tx: mpsc::Sender<Command>,
    pr: PullRequest,
    run: RunId,
    (job, work): (Job, &Work),
    queued: &mut Queued,
    mut cancelled: oneshot::Receiver<()>,
) -> Result<Value> {
    let github = &shared.github;
    let reading = work.usage.open("reading");
    let (token, state, settings) = tokio::select! {
        biased;
        _=&mut cancelled=>return Ok(json!({"status":"cancelled"})),
        result=async{
            let token=github.token(job.installation).await?;
            let state=github.state(&pr,&token).await?;
            tx.send(Command::Head(run,state.head.sha.clone())).await.map_err(|_|"scheduler stopped")?;
            Result::Ok((token,state,shared.settings(&pr.repo).await))
        }=>result?,
    };
    let _ = work.title.set(state.title.clone());
    if !eligible(&shared, &settings, &pr, &state, job.manual).await {
        return Ok(json!({"status":"skipped"}));
    }
    let only = if job.rest {
        let store = shared.store.as_ref().ok_or("missing database")?;
        // There can be a push while it waits.
        if !job.manual && !store.review_failed(&pr, &state.head.sha).await? {
            return Ok(json!({"status":"skipped"}));
        }
        // Read after admission, since the previous run may have covered them.
        let remaining = store.progress(&pr).await?.unwrap_or_default().remaining;
        if remaining.is_empty() {
            return Ok(json!({"status":"skipped"}));
        }
        Some(remaining)
    } else {
        None
    };
    let target = Target {
        github,
        pr: &pr,
        token: &token,
        sha: &state.head.sha,
    };
    // A check may already exist on GitHub before we receive its ID. Never
    // interrupt its creation or completion, including during server shutdown.
    let started = if shared.publish {
        let ours = queued.take_if(|(_, sha)| *sha == state.head.sha);
        let started = target.start(ours.map(|(id, _)| id)).await;
        if let Ok(id) = started {
            remember(&shared, &pr, job.installation, (id, target.sha)).await;
        }
        Some(started)
    } else {
        None
    };
    let processed = tokio::select! {
        biased;
        _=&mut cancelled=>Ok((json!({"status":"cancelled"}),Check::cancelled(),None)),
        result=analyze(&shared,&settings,&target,&state,job.manual,only,(&work.usage,reading))=>result,
    };
    let (mut output, check, record) = processed.unwrap_or_else(|reason| {
        (
            json!({"status":"failed","reason":reason}),
            Check::failed(),
            None,
        )
    });
    if shared.publish || settings.walkthrough {
        output["conclusion"] = json!(check.conclusion);
    }
    if let Some(start) = started {
        let completion = match start {
            Ok(id) => finish(&shared, &pr, job.installation, (id, target.sha), &check).await,
            Err(reason) => Err(reason),
        };
        output["check_published"] = json!(completion.is_ok());
        if let Err(reason) = completion {
            output["check_error"] = json!(reason);
            eprintln!(
                "Mithrandiff check unavailable for {}#{}: {reason}",
                pr.repo, pr.number
            );
        }
    }
    // A push or shutdown must not lose the history of findings already posted.
    if let (Some(store), Some(record)) = (&shared.store, record) {
        let saved = store.record(&pr, &record).await;
        output["history_saved"] = json!(saved.is_ok());
        match saved {
            Ok(id) => {
                let _ = work.review.set(id);
                let _ = work.dropped.set(record.dropped.clone());
            }
            Err(reason) => eprintln!(
                "Mithrandiff review history not saved for {}#{}: {reason}",
                pr.repo, pr.number
            ),
        }
        // As in Python, only the server announces reviews.
        if output["status"] != "stale" && shared.local.is_none() {
            notices::reviewed(&shared, &pr, &record);
        }
    }
    Ok(output)
}

/// What changed since the last complete review, if there was one.
async fn since(shared: &Shared, target: &Target<'_>) -> Result<Option<Since>> {
    let Some(store) = &shared.store else {
        return Ok(None);
    };
    let Some(progress) = store.progress(target.pr).await? else {
        return Ok(None);
    };
    if progress.commit.is_empty() {
        return Ok(None);
    }
    let diff = target.since(&progress.commit).await?;
    Ok(diff.map(|diff| Since {
        diff,
        reviewed: progress.reviewed,
    }))
}

/// What the model is told not to raise again. With a personal token, the badge
/// separates our findings from comments that person wrote.
async fn earlier(shared: &Shared, target: &Target<'_>, threads: Vec<Thread>) -> Vec<Earlier> {
    let ours = threads
        .into_iter()
        .filter(|t| delivery::severity(&t.body).is_some());
    let mut found = vec![];
    let mut allowed = HashMap::new();
    // The code under an open but outdated one changed, so look again.
    for t in ours.filter(|t| t.resolved || !t.outdated) {
        let mut rejected = None;
        // Who opened a thread again took its rejection back.
        for (actor, text) in t.said.iter().rev().filter(|_| t.resolved) {
            let Some(reason) = command::rejection(text, &shared.names(text).await) else {
                continue;
            };
            // Whoever may not reject a finding must not silence it with a reason either.
            if !allowed.contains_key(&actor.login) {
                let may = command::may_reject(shared, target, actor).await;
                let may = may.unwrap_or_else(|reason| {
                    eprintln!(
                        "Mithrandiff ignores a rejection by {}: {reason}",
                        actor.login
                    );
                    false
                });
                allowed.insert(actor.login.clone(), may);
            }
            if allowed[&actor.login] {
                rejected = Some(reason);
                break;
            }
        }
        found.push(Earlier {
            path: t.path,
            line: t.line,
            title: delivery::title(&t.body),
            resolved: t.resolved,
            rejected,
        });
    }
    found
}

/// The rules for what this pull request changes.
async fn applicable(
    rules: Vec<(String, String)>,
    decided: &BTreeMap<String, bool>,
    target: &Target<'_>,
    base: Option<&str>,
    plan: &Plan,
) -> Vec<String> {
    let changed = plan.selected();
    let mut wanted = rules.iter().flat_map(|(_, only)| names(only));
    // Files of the others are known by their names.
    let search = wanted.any(|name| has_projects(&name) && !decided.contains_key(&name));
    let mut listed = BTreeSet::new();
    let mut unknown = search && !changed.is_empty();
    // From the base, so that a pull request cannot remove a marker to avoid the rules.
    if let Some(sha) = base.filter(|_| unknown) {
        // GitHub also accepts the commit as the tree.
        let at = Snapshot {
            commit: sha.into(),
            tree: sha.into(),
        };
        match target
            .github
            .files(&target.pr.repo, &at, target.token)
            .await
        {
            Ok(files) => {
                listed = files;
                unknown = false;
            }
            Err(reason) => eprintln!(
                "Mithrandiff keeps all rules for {}#{}, technologies not detected: {reason}",
                target.pr.repo, target.pr.number
            ),
        }
    }
    // It can also add a project, whose marker may be left out of this review.
    let projects = Projects::find(listed.iter().chain(plan.paths()).map(String::as_str));
    matching(rules, decided, &projects, unknown, changed)
}

fn names(only: &str) -> Vec<String> {
    let names = only.split(',').filter(|name| !name.is_empty());
    names.map(Into::into).collect()
}

/// The rules for these files. `unknown` if the projects could not be found.
pub(crate) fn matching(
    rules: Vec<(String, String)>,
    decided: &BTreeMap<String, bool>,
    projects: &Projects,
    unknown: bool,
    changed: &[String],
) -> Vec<String> {
    let applies = |name: &String| match decided.get(name) {
        Some(&on) => on,
        // Better a rule too many, as the model reads what it is for.
        None => {
            unknown && has_projects(name) || changed.iter().any(|path| projects.uses(name, path))
        }
    };
    let rules = rules.into_iter().filter_map(|(text, only)| {
        if only.is_empty() {
            return Some(text);
        }
        let mut names = names(&only);
        names.retain(applies);
        (!names.is_empty()).then(|| format!("Only for {} files: {text}", names.join(" and ")))
    });
    rules.collect()
}

/// The open threads, or None after three failures. Without them, every finding that
/// is still open would be posted again.
async fn open_threads(target: &Target<'_>) -> Option<Vec<Thread>> {
    for wait in [1, 3, 0] {
        match target.threads().await {
            Ok(threads) => return Some(threads),
            Err(_) if wait > 0 => tokio::time::sleep(Duration::from_secs(wait)).await,
            Err(reason) => eprintln!(
                "Mithrandiff open threads not read for {}#{}: {reason}",
                target.pr.repo, target.pr.number
            ),
        }
    }
    None
}

async fn analyze(
    shared: &Shared,
    settings: &Settings,
    target: &Target<'_>,
    state: &State,
    manual: bool,
    only: Option<BTreeSet<String>>,
    (usage, reading): (&Usage, Usage),
) -> Result<(Value, Check, Option<Record>)> {
    let started = Instant::now();
    settings.excluded()?;
    let rest = only.is_some();
    let github = target.github;
    let pr = target.pr;
    let diff = github.diff(pr, target.token).await?;
    let mut cfg = settings.config.clone();
    let mut rules = vec![];
    // Like Python, review without the rules if they cannot be read.
    if let Some(store) = &shared.store {
        match store.guidance(pr).await {
            Ok(found) => rules = found,
            Err(reason) => {
                eprintln!(
                    "Mithrandiff rules not loaded for {}#{}: {reason}",
                    pr.repo, pr.number
                )
            }
        }
    }
    if let Some(store) = &shared.store {
        match store.conventions(pr).await {
            Ok(text) => cfg.conventions = text,
            Err(reason) => {
                eprintln!(
                    "Mithrandiff conventions not loaded for {}#{}: {reason}",
                    pr.repo, pr.number
                )
            }
        }
    }
    cfg.title = state.title.clone();
    let description = walkthrough::authored(state.body.as_deref().unwrap_or_default());
    cfg.description = description.clone();
    cfg.only_paths = only;
    cfg.bot_name = shared.bot.clone();
    // Who asks for a review gets a full one.
    if !manual && !rest {
        cfg.since = since(shared, target).await.unwrap_or_else(|reason| {
            eprintln!(
                "Mithrandiff reviews {}#{} in full: {reason}",
                pr.repo, pr.number
            );
            None
        });
    }
    let follow_up = cfg.since.is_some();
    if follow_up {
        // Only warnings and blockers from now on, or a pull request is never done.
        cfg.round = 2;
        reading.note("Marked what is new since the last complete review".into());
    }
    let mut plan = Plan::prepare(&diff, cfg, |s| s.chars().count() / 4)?;
    let base = state.base.sha.as_deref();
    let rules = applicable(rules, &settings.technologies, target, base, &plan).await;
    plan.set_rules(rules);
    // From the base, as the author of the pull request must not change the rules.
    if let Some(sha) = &state.base.sha {
        let base = Target { sha, ..*target };
        context::add_folder_rules(&mut plan, &Source::Github(&base)).await;
    }
    let dependents = links::dependents(shared, pr, state.private()).await;
    context::add(shared, target, &mut plan, &dependents).await;
    vulnerabilities::check(shared, target, &mut plan).await;
    if plan.asks_about_dependencies()
        && let Some(store) = &shared.store
    {
        match store.packages(pr).await {
            Ok(names) => plan.set_packages(names),
            Err(reason) => {
                eprintln!(
                    "Mithrandiff packages not loaded for {}#{}: {reason}",
                    pr.repo, pr.number
                )
            }
        }
    }
    drop(reading);
    let tools = Tools::new(Source::Github(target), &settings.config, &plan);
    // Before the check for fixed threads, which does not read replies and could
    // close a wrong finding as fixed.
    if settings.auto_resolve
        && shared.publish
        && !plan.selected().is_empty()
        && let Err(reason) = replies::run(
            shared,
            settings,
            target,
            (&plan, tools.as_ref()),
            state,
            usage,
        )
        .await
    {
        eprintln!(
            "Mithrandiff replies not read for {}#{}: {reason}",
            pr.repo, pr.number
        );
    }
    // A failure here leaves threads open and must not stop the review.
    let resolution = if settings.auto_resolve && !github.is_forgejo() {
        Some(
            resolve::run(shared, settings, target, usage)
                .await
                .unwrap_or_else(|reason| json!({"error":reason})),
        )
    } else {
        None
    };
    // After that, so that threads it just closed count as resolved.
    if !plan.selected().is_empty() {
        let (threads, checks) =
            futures_util::future::join(target.all_threads(), target.checks()).await;
        match checks {
            Ok((checks, _)) => plan.set_checks(checks.into_iter().map(|(name, _)| name).collect()),
            Err(reason) => eprintln!(
                "Mithrandiff reviews {}#{} without knowing its CI: {reason}",
                pr.repo, pr.number
            ),
        }
        match threads {
            Ok(threads) => plan.set_earlier(earlier(shared, target, threads).await),
            Err(reason) => eprintln!(
                "Mithrandiff earlier findings not loaded for {}#{}: {reason}",
                pr.repo, pr.number
            ),
        }
    }
    // Someone at the command line waits for the answer.
    let patience = match shared.local {
        Some(_) => Duration::ZERO,
        None => settings.patience,
    };
    let report = settings
        .model
        .review(
            plan,
            tools.as_ref(),
            Some((target, patience)),
            settings.walkthrough,
            settings.minimum.is_some(),
            usage.clone(),
        )
        .await?;
    let outcome = &report.outcome;
    let skipped = outcome.skip_reason.is_some();
    // The security pass can still report findings when every chunk failed.
    let all_failed = outcome.failed_chunks > 0
        && outcome.failed_chunks == outcome.total_chunks
        && outcome.comments.is_empty();
    let threads = if !skipped && !all_failed && (shared.publish || settings.walkthrough) {
        open_threads(target).await
    } else {
        Some(vec![])
    };
    let mut review = Review::prepare(&report, threads.as_deref(), settings.minimum);
    let mut errors = report.errors.clone();
    if shared.publish || shared.show_findings {
        let about = (state.title.as_str(), description.as_str());
        errors.extend(resummarize(settings, &report, &mut review, about).await);
    }
    let mut notes = String::new();
    // `review-rest` describes only the remaining files.
    if settings.pr_summary != Mode::Disable
        && shared.publish
        && !rest
        && let Some(summary) = &report.described.summary
    {
        let messages = release_notes(
            summary,
            &report.described.changes,
            &state.title,
            &description,
            settings.config.instructions(),
        );
        let usage = usage.open("pr_summary");
        match settings
            .model
            .complete(messages, &usage, Some(0.0), false)
            .await
        {
            Ok(reply) => notes = cap(without_thoughts(&reply).unwrap_or_default()),
            Err(reason) => {
                usage.fail(&reason);
                errors.push(json!({"stage":"pr_summary","reason":reason}));
            }
        }
    }
    let latest = github.state(pr, target.token).await?;
    if latest.head.sha != target.sha || !eligible(shared, settings, pr, &latest, manual).await {
        return Ok((json!({"status":"stale"}), Check::cancelled(), None));
    }
    let _posting = shared.publish.then(|| usage.open("posting"));
    let receipt = if !shared.publish {
        Receipt::new(Delivery::Preview, 0, 0)
    } else if review.comments.is_empty() {
        Receipt::new(Delivery::Skipped, 0, 0)
    } else {
        review.post(target).await
    };
    let delivery = receipt.status;
    let interrupted = matches!(delivery, Delivery::Stale);
    let mut described = None;
    if shared.publish
        && !interrupted
        && let Some(text) = walkthrough::render(
            &report,
            &review,
            settings.minimum,
            &settings.config.review,
            &dependents,
            &shared.bot,
            target.sha,
        )
    {
        let kept = rescore::State::new(&report, &review, delivery, target.sha);
        let text = text + &kept.map(|state| state.hidden()).unwrap_or_default();
        let posted = target.upsert(&walkthrough::MARKERS, &text).await;
        if let Err(reason) = posted {
            eprintln!(
                "Mithrandiff walkthrough not posted for {}#{}: {reason}",
                pr.repo, pr.number
            );
        }
        described = Some(posted.is_ok());
    }
    if !interrupted && !notes.is_empty() {
        // Read it again, as the author can edit it during the review.
        let written = match github.state(pr, target.token).await {
            Ok(now) if now.head.sha == target.sha => {
                let body = now.body.unwrap_or_default();
                let text = walkthrough::describe(&body, &notes, settings.pr_summary);
                target.set_description(&text).await
            }
            Ok(_) => Ok(()), // The review of the new commit will do it.
            Err(reason) => Err(reason),
        };
        if let Err(reason) = written {
            eprintln!(
                "Mithrandiff summary not added to {}#{}: {reason}",
                pr.repo, pr.number
            );
        }
    }
    // A read-only trial must not change the progress Python relies on.
    let record = (shared.store.is_some()
        && shared.publish
        && (!interrupted || receipt.delivered > 0))
        .then(|| {
            let author = state.user.clone().unwrap_or_default();
            let complete = !rest
                && outcome.failed_chunks + outcome.failed_security == 0
                && matches!(delivery, Delivery::Delivered | Delivery::Skipped);
            let mut stored = receipt.outcome(&report, review.kept.len(), &settings.model);
            stored["follow_up"] = json!(follow_up);
            stored["sha"] = json!(target.sha);
            Record {
                title: state.title.clone(),
                url: state.html_url.clone(),
                author: author.login,
                avatar: author.avatar_url,
                comments: review.kept.iter().map(|&c| c.clone()).collect(),
                key_issues: review.key_issues.len(),
                total_paths: outcome.total_paths.clone(),
                reviewed_paths: outcome.reviewed_paths.clone(),
                skipped_paths: outcome.skipped_paths.clone(),
                failed_paths: outcome.failed_paths.clone(),
                lines_changed: lines_changed(&diff),
                tokens: report.usage.tokens(),
                duration: started.elapsed(),
                dropped: review.dropped(&report),
                outcome: stored,
                reviewed_sha: complete.then(|| target.sha.to_owned()),
            }
        });
    let check = Check::evaluate(&report, &review, delivery, settings.walkthrough);
    if interrupted {
        return Ok((json!({"status":"stale"}), check, record));
    }
    let mut result = result(&report, &review, errors);
    result["sha"] = json!(target.sha);
    result["delivery"] = json!(delivery);
    result["threads_available"] = json!(threads.is_some());
    result["thread_resolution"] = json!(resolution);
    result["walkthrough_published"] = json!(described);
    if shared.show_findings {
        result["comments"] = json!(outcome.comments);
        result["summary"] = json!(review.summary);
        result["walkthrough"] = json!(report.described.summary);
    }
    if shared.local.is_some() {
        local::detail(
            &mut result,
            settings,
            &report,
            &review,
            &dependents,
            &shared.bot,
            target.sha,
        );
    }
    Ok((result, check, record))
}

/// Without this, the summary can mention findings that were dropped. Returns the
/// error for the diagnostics if the model fails.
pub(crate) async fn resummarize(
    settings: &Settings,
    report: &Report,
    review: &mut Review<'_>,
    (title, description): (&str, &str),
) -> Option<Value> {
    if !settings.config.review.include_summary
        || report.outcome.failed_chunks > 0
        || review.kept.is_empty()
    {
        return None;
    }
    let messages = summarize(
        &review.kept,
        title,
        description,
        settings.config.instructions(),
    );
    let usage = report.usage.open("summary");
    match settings
        .model
        .complete(messages, &usage, Some(0.0), false)
        .await
    {
        Ok(reply) => {
            let text = cap(without_thoughts(&reply).unwrap_or_default());
            if !text.is_empty() {
                review.summary = text;
            }
            None
        }
        Err(reason) => {
            usage.fail(&reason);
            Some(json!({"stage":"summary","reason":reason}))
        }
    }
}

/// What every review reports, wherever its diff came from.
pub(crate) fn result(report: &Report, review: &Review<'_>, errors: Vec<Value>) -> Value {
    let outcome = &report.outcome;
    let status = if outcome.failed_chunks + outcome.failed_security > 0 {
        "incomplete"
    } else if outcome.skip_reason.is_some() {
        "skipped"
    } else {
        "completed"
    };
    json!({
        "status":status,"reviewed_files":outcome.reviewed_paths.len(),
        "total_chunks":outcome.total_chunks,"failed_chunks":outcome.failed_chunks,"security_failed":outcome.failed_security > 0,
        "skipped_files":outcome.skipped_paths.len(),"token_usage":report.usage,"model_errors":errors,
        "findings":outcome.comments.len(),"has_blocker":outcome.has_blocker(),"confidence":review.verdict,
    })
}
