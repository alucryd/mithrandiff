//! Update the score once a person dismissed a finding, without another review.
//! The walkthrough holds what that takes, so this needs no database.
use crate::{
    Result, Shared,
    delivery::{Check, Delivery, Review, severity, title},
    github::{Target, Thread},
    model::Report,
    walkthrough::{MARKERS, rewrite},
};
use mithrandiff_core::confidence::{Findings, Score, Severity};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

const STATE: &str = "<!-- mithrandiff:state ";

/// Two dismissals at once must not undo each other's update.
static TURN: Mutex<()> = Mutex::const_new(());

#[derive(Deserialize, Serialize)]
struct Finding {
    path: String,
    line: u64,
    severity: Severity,
    title: String,
}

impl Finding {
    fn is(&self, t: &Thread) -> bool {
        (&self.path, self.line) == (&t.path, t.line)
            && severity(&t.body) == Some(self.severity)
            && title(&t.body) == self.title.trim()
    }
}

/// What a complete review based its score on.
#[derive(Deserialize, Serialize)]
pub(crate) struct State {
    commit: String,
    initial: Score,
    /// The model's words for its score.
    label: String,
    reason: String,
    unverified: bool,
    findings: Vec<Finding>,
}

impl State {
    /// None if something other than the findings limits the score.
    pub fn new(report: &Report, review: &Review, delivery: Delivery, commit: &str) -> Option<Self> {
        let outcome = &report.outcome;
        let complete = outcome.failed_chunks + outcome.failed_security == 0
            && outcome.skip_reason.is_none()
            && outcome.skipped_paths.is_empty()
            && matches!(delivery, Delivery::Delivered | Delivery::Skipped);
        // Without the open threads there is no final score either.
        review.verdict.score.filter(|_| complete)?;
        let counted = review.kept.iter().filter(|c| !c.is_simplification());
        Some(Self {
            commit: commit.into(),
            initial: report.described.score?,
            label: report.described.label.clone(),
            reason: report.described.reason.clone(),
            unverified: !outcome.unverified.is_empty(),
            findings: counted
                .map(|c| Finding {
                    path: c.path.clone(),
                    line: c.end_line.unwrap_or(c.line),
                    severity: c.severity,
                    title: c.title.clone(),
                })
                .collect(),
        })
    }

    /// A comment that GitHub does not show.
    pub fn hidden(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_default();
        // Nothing in it may end the comment.
        format!("\n{STATE}{} -->", json.replace('>', "\\u003e"))
    }

    fn read(body: &str) -> Option<Self> {
        let (json, _) = body.rsplit_once(STATE)?.1.split_once(" -->")?;
        serde_json::from_str(json).ok()
    }

    /// As if the review had not had the findings that were dismissed.
    fn findings(&self, threads: &[Thread], dismissed: &str) -> Findings {
        let is_open = |t: &Thread| !t.resolved && !t.outdated && t.id != dismissed;
        let (open, closed): (Vec<_>, Vec<_>) = threads.iter().partition(|t| is_open(t));
        // One without a thread was not dismissed, so it still counts.
        let counts = |f: &&Finding| {
            open.iter().any(|t| f.is(t)) || !closed.iter().any(|t| !t.outdated && f.is(t))
        };
        let earlier = open
            .iter()
            .filter(|t| !self.findings.iter().any(|f| f.is(t)));
        Findings {
            initial: Some(self.initial),
            comments: self
                .findings
                .iter()
                .filter(counts)
                .map(|f| f.severity)
                .collect(),
            open: earlier.filter_map(|t| severity(&t.body)).collect(),
            unverified: self.unverified,
            ..Findings::default()
        }
    }
}

/// The new score, or None if the next review has to find it, because the commit
/// changed, a review is running, or the last one was not complete.
pub(crate) async fn update(
    shared: &Shared,
    target: &Target<'_>,
    dismissed: &Thread,
) -> Result<Option<Score>> {
    let _turn = TURN.lock().await;
    let Some((comment, body)) = target.own_comment(&MARKERS).await? else {
        return Ok(None);
    };
    let Some(state) = State::read(&body) else {
        return Ok(None);
    };
    let latest = target.github.state(target.pr, target.token).await?;
    if latest.head.sha != state.commit || latest.state != "open" {
        return Ok(None);
    }
    let target = Target {
        sha: &state.commit,
        ..*target
    };
    let check = target.own_check().await?;
    // Only one that ended with a score. Others say that something went wrong.
    if check.as_ref().is_some_and(|c| !c.scored) {
        return Ok(None);
    }
    let minimum = shared.settings(&target.pr.repo).await.minimum;
    let threads = target.all_threads().await?;
    let findings = state.findings(&threads, &dismissed.id);
    let verdict = findings.evaluate(minimum);
    let own = (state.label.clone(), state.reason.clone());
    let body = body.replace("\r\n", "\n");
    let text = rewrite(
        &body,
        &verdict,
        findings.basis(),
        own,
        minimum,
        |path, line| {
            let near = |t: &Thread| t.path == path && t.line.abs_diff(line) <= 3;
            let open = |t: &&Thread| !t.resolved && t.id != dismissed.id;
            near(dismissed) && !threads.iter().filter(open).any(near)
        },
    );
    if text != body {
        target.edit_comment(comment, &text).await?;
    }
    if let Some(check) = check {
        let new = Check::scored(&verdict, minimum);
        target
            .finish(check.id, new.conclusion, &new.title, &new.summary)
            .await?;
    }
    Ok(verdict.score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: &str, line: u64, severity: &str, resolved: bool) -> Thread {
        Thread {
            id: id.into(),
            path: "a.rs".into(),
            line,
            resolved,
            body: format!("<!-- mithrandiff:finding {severity} bug -->\nx\n\n**T**\n\nWhy"),
            ..Thread::default()
        }
    }

    #[test]
    fn dismissed_findings_no_longer_count() {
        let finding = |line, severity| Finding {
            path: "a.rs".into(),
            line,
            severity,
            title: "T".into(),
        };
        let state = State {
            commit: "c".into(),
            initial: Score::try_from(4).unwrap(),
            label: "a --> b".into(),
            reason: String::new(),
            unverified: false,
            findings: vec![
                finding(1, Severity::Blocker),
                finding(2, Severity::Suggestion),
            ],
        };
        let body = format!("Text{}", state.hidden());
        assert_eq!(body.matches("-->").count(), 1);
        let state = State::read(&body).unwrap();
        assert_eq!(state.label, "a --> b");
        let score = |threads: &[Thread], dismissed| {
            let verdict = state.findings(threads, dismissed).evaluate(None);
            verdict.score.unwrap().get()
        };
        let mut threads = vec![
            thread("one", 1, "blocker", false),
            thread("two", 2, "suggestion", false),
        ];
        assert_eq!(score(&threads, ""), 2);
        // The suggestion is left, so the model's own score stands.
        assert_eq!(score(&threads, "one"), 4);
        threads[0].resolved = true;
        assert_eq!(score(&threads, "two"), 5);
        // From an earlier review.
        threads.push(thread("old", 9, "blocker", false));
        assert_eq!(score(&threads, "two"), 2);
        // GitHub did not take the comment, so nobody can have dismissed it.
        assert_eq!(score(&threads[1..2], "two"), 2);
    }
}
