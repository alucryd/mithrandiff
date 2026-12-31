//! What is running now and how far it is, for the dashboard. In memory only.
use mithrandiff_core::scheduler::PullRequest;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, LazyLock, Mutex, OnceLock, Weak,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

#[derive(Default, Serialize)]
struct Counts {
    prompt_tokens: u64,
    completion_tokens: u64,
    attempts: u64,
}

struct Step {
    name: &'static str,
    /// Of `parts`, counted from one.
    part: usize,
    parts: usize,
    begun: Instant,
    took: Option<Duration>,
    model: String,
    effort: String,
    counts: Counts,
    /// Of the prompt tokens, if the server says so.
    cached: u64,
    /// Of the completion tokens, if the server says so.
    thinking: u64,
    /// Findings that the second look added, and how many of them were kept.
    second_look: (usize, usize),
    files_read: usize,
    searches: usize,
    /// Reads and searches that brought nothing.
    empty: usize,
    notes: Vec<String>,
    error: Option<String>,
}

#[derive(Default)]
struct Log {
    total: Counts,
    steps: Vec<Step>,
}

/// Ends its step once the last handle is gone, however the work stopped.
struct Open {
    log: Arc<Mutex<Log>>,
    index: usize,
}

impl Drop for Open {
    fn drop(&mut self) {
        let step = &mut self.log.lock().unwrap().steps[self.index];
        step.took = Some(step.begun.elapsed());
    }
}

/// Counts model requests, in total and for the step this is a handle of.
#[derive(Clone, Default)]
pub(crate) struct Usage {
    log: Arc<Mutex<Log>>,
    step: Option<Arc<Open>>,
}

impl Serialize for Usage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.log.lock().unwrap().total.serialize(serializer)
    }
}

impl Usage {
    pub fn open(&self, name: &'static str) -> Self {
        self.part(name, 1, 1)
    }

    pub fn part(&self, name: &'static str, part: usize, parts: usize) -> Self {
        let mut log = self.log.lock().unwrap();
        log.steps.push(Step {
            name,
            part,
            parts,
            begun: Instant::now(),
            took: None,
            model: String::new(),
            effort: String::new(),
            counts: Counts::default(),
            cached: 0,
            thinking: 0,
            second_look: (0, 0),
            files_read: 0,
            searches: 0,
            empty: 0,
            notes: vec![],
            error: None,
        });
        let index = log.steps.len() - 1;
        let log = self.log.clone();
        let step = Some(Arc::new(Open { log, index }));
        Self {
            log: self.log.clone(),
            step,
        }
    }

    fn update(&self, change: impl FnOnce(&mut Step)) {
        if let Some(open) = &self.step {
            change(&mut self.log.lock().unwrap().steps[open.index]);
        }
    }

    fn count(&self, change: impl Fn(&mut Counts)) {
        change(&mut self.log.lock().unwrap().total);
        self.update(|step| change(&mut step.counts));
    }

    /// The same for every step of a review, index run or answer.
    pub fn operation(&self) -> usize {
        Arc::as_ptr(&self.log) as usize
    }

    pub fn attempt(&self) {
        self.count(|counts| counts.attempts += 1);
    }

    pub fn add(&self, prompt: u64, completion: u64) {
        self.count(|counts| {
            counts.prompt_tokens += prompt;
            counts.completion_tokens += completion;
        });
    }

    /// How many of the tokens were cached, and how many the model thought.
    pub fn detail(&self, cached: u64, thinking: u64) {
        self.update(|step| {
            step.cached += cached;
            step.thinking += thinking;
        });
    }

    /// Known once the review is done. The number is for all parts of the review pass, on
    /// the last one.
    pub fn second_look(&self, found: usize, kept: usize) {
        let mut log = self.log.lock().unwrap();
        if let Some(step) = log.steps.iter_mut().rfind(|step| step.name == "review") {
            step.second_look = (found, kept);
        }
    }

    /// The model that answers, and how hard it thinks.
    pub fn using(&self, model: &str, effort: Option<&str>) {
        self.update(|step| {
            step.model = model.into();
            step.effort = effort.unwrap_or_default().into();
        });
    }

    /// The model used this tool, and got `answer`.
    pub fn looked(&self, tool: &str, answer: &str) {
        self.update(|step| {
            match tool {
                "read_file" => step.files_read += 1,
                "grep_repo" | "read_symbol" | "find_callers" => step.searches += 1,
                _ => return,
            }
            // A message on its own. Before or after code, there is a blank line.
            let reason = answer.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
            if let Some(reason) = reason.filter(|s| !s.contains("\n\n")) {
                step.empty += 1;
                step.notes.push(reason.chars().take(300).collect());
            }
        });
    }

    /// Something that did not go as planned but did not stop the step.
    pub fn note(&self, text: String) {
        self.update(|step| step.notes.push(text));
    }

    pub fn fail(&self, reason: &str) {
        self.update(|step| step.error = Some(reason.into()));
    }

    pub fn tokens(&self) -> u64 {
        let total = &self.log.lock().unwrap().total;
        total.prompt_tokens + total.completion_tokens
    }

    /// The steps so far. Members are not told why something failed.
    pub fn steps(&self, admin: bool) -> Vec<Value> {
        let log = self.log.lock().unwrap();
        let shown = log.steps.iter().filter(|step| {
            // A review that replaces another one waits a moment for it to stop.
            let brief = |took: Duration| took < Duration::from_secs(1);
            step.name != "waiting" || !step.took.is_some_and(brief)
        });
        let shown = shown.map(|step| {
            let mut value = json!({"name":step.name,"part":step.part,"parts":step.parts,
                "active":step.took.is_none(),
                "duration_ms":millis(step.took.unwrap_or_else(|| step.begun.elapsed())),
                "model":step.model,"effort":step.effort,"requests":step.counts.attempts,
                "tokens":step.counts.prompt_tokens + step.counts.completion_tokens,
                "cached_tokens":step.cached,"thinking_tokens":step.thinking,
                "second_look_found":step.second_look.0,"second_look_kept":step.second_look.1,
                "files_read":step.files_read,"searches":step.searches,
                "empty":step.empty,"failed":step.error.is_some()});
            if admin {
                value["error"] = json!(step.error);
                value["notes"] = json!(step.notes);
            }
            value
        });
        shown.collect()
    }
}

fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// A review, an index run or an answer that is waiting or running.
pub(crate) struct Work {
    /// Tells two runs for the same pull request apart, also after a restart.
    id: u64,
    kind: &'static str,
    repo: String,
    number: Option<u64>,
    pub title: OnceLock<String>,
    pub begun: Instant,
    /// The ID of the stored review.
    pub review: OnceLock<i32>,
    /// What it found but did not post.
    pub dropped: OnceLock<Value>,
    pub usage: Usage,
    /// Files, only for an index run.
    pub done: AtomicUsize,
    pub total: AtomicUsize,
}

/// Work is on the board for as long as somebody holds it.
#[derive(Default)]
pub(crate) struct Board(Mutex<Vec<Weak<Work>>>);

impl Board {
    pub fn pull_request(&self, kind: &'static str, pr: &PullRequest) -> Arc<Work> {
        self.add(kind, &pr.repo, Some(pr.number.get()))
    }

    pub fn add(&self, kind: &'static str, repo: &str, number: Option<u64>) -> Arc<Work> {
        static NEXT: LazyLock<AtomicU64> =
            LazyLock::new(|| AtomicU64::new(UNIX_EPOCH.elapsed().map_or(1, millis)));
        let work = Arc::new(Work {
            id: NEXT.fetch_add(1, Relaxed),
            kind,
            repo: repo.into(),
            number,
            title: OnceLock::new(),
            begun: Instant::now(),
            review: OnceLock::new(),
            dropped: OnceLock::new(),
            usage: Usage::default(),
            done: AtomicUsize::new(0),
            total: AtomicUsize::new(0),
        });
        let mut board = self.0.lock().unwrap();
        board.retain(|work| work.strong_count() > 0);
        board.push(Arc::downgrade(&work));
        work
    }

    /// The oldest first.
    pub fn list(&self, admin: bool) -> Vec<Value> {
        let board = self.0.lock().unwrap();
        let works = board.iter().filter_map(Weak::upgrade).map(|work| {
            let (owner, repo) = work.repo.rsplit_once('/').unwrap_or(("", &work.repo));
            json!({"id":work.id,"kind":work.kind,"owner":owner,"repo":repo,"pr_number":work.number,
                "pr_title":work.title.get(),"duration_ms":millis(work.begun.elapsed()),
                "steps":work.usage.steps(admin),"done":work.done.load(Relaxed),
                "total":work.total.load(Relaxed)})
        });
        works.collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_work_until_it_is_dropped() {
        let board = Board::default();
        let work = board.add("review", "group/team/app", Some(7));
        let first = work.usage.part("review", 1, 2);
        let same = first.clone();
        first.attempt();
        first.add(10, 5);
        first.fail("private");
        first.looked("read_symbol", "[no `add` found]");
        let other = "[no `add` found in `B`; others:]\n\n`a.rs`\n\n[3 files were not read]";
        first.looked("read_symbol", other);
        drop(first);
        let shown = &board.list(false)[0];
        assert_eq!(shown["owner"], "group/team");
        let step = &shown["steps"][0];
        assert_eq!(
            (&step["active"], &step["failed"]),
            (&json!(true), &json!(true))
        );
        assert_eq!((&step["tokens"], step.get("error")), (&json!(15), None));
        drop(same);
        let step = &board.list(true)[0]["steps"][0];
        assert_eq!(
            (&step["searches"], &step["notes"]),
            (&json!(2), &json!(["no `add` found"]))
        );
        assert_eq!(
            (&step["active"], &step["error"]),
            (&json!(false), &json!("private"))
        );
        // Without a step, only the total counts.
        work.usage.attempt();
        assert_eq!(json!(work.usage)["attempts"], 2);
        drop(work);
        assert!(board.list(true).is_empty());
    }
}
