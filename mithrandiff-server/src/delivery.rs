//! GitHub review formatting and check policy. Never publish provider errors.
use crate::{
    github::{Target, Thread},
    model::{Model, Report},
    store::text,
};
use mithrandiff_core::{
    confidence::{Basis, Findings, Score, Severity, Verdict},
    review::Comment,
};
use serde::Serialize;
use serde_json::{Value, json};

/// GitHub only shows images from a public address, not from the binary.
macro_rules! image {
    ($name:literal) => {
        concat!(
            "https://raw.githubusercontent.com/alucryd/mithrandiff/main/.github/assets/review/",
            $name,
            ".svg"
        )
    };
}
/// Goes before a heading.
pub(crate) const MARK: &str = concat!(
    "<img src=\"",
    image!("mark"),
    "\" width=\"24\" align=\"top\" alt=\"\">"
);

/// An image, as filled and empty characters differ in size in most fonts.
pub(crate) fn stars(score: Score) -> String {
    format!(
        concat!(
            "<img src=\"",
            image!("confidence-{}"),
            "\" align=\"top\" alt=\"\">"
        ),
        score.get()
    )
}

/// Severity, its name, its badge, and the line that older comments have instead.
const SEVERITIES: [(Severity, &str, &str, &str); 4] = [
    (
        Severity::Blocker,
        "blocker",
        concat!(
            "<img src=\"",
            image!("blocker"),
            "\" align=\"top\" alt=\"Blocker\">"
        ),
        "🛑 Blocker — must fix before merge",
    ),
    (
        Severity::Warning,
        "warning",
        concat!(
            "<img src=\"",
            image!("warning"),
            "\" align=\"top\" alt=\"Warning\">"
        ),
        "⚠️ Warning",
    ),
    (
        Severity::Suggestion,
        "suggestion",
        concat!(
            "<img src=\"",
            image!("suggestion"),
            "\" align=\"top\" alt=\"Suggestion\">"
        ),
        "💡 Suggestion",
    ),
    (
        Severity::Nitpick,
        "nitpick",
        concat!(
            "<img src=\"",
            image!("nitpick"),
            "\" align=\"top\" alt=\"Nitpick\">"
        ),
        "💬 Nitpick",
    ),
];

/// Starts a finding, followed by its severity and category.
const FINDING: &str = "<!-- mithrandiff:finding ";

fn tag(body: &str) -> Option<(&str, &str)> {
    let line = body.lines().next()?.trim_end();
    line.strip_prefix(FINDING)?
        .strip_suffix(" -->")?
        .split_once(' ')
}

const CATEGORIES: [(&str, &str); 12] = [
    ("bug", "Bug"),
    ("security", "Security issue"),
    ("performance", "Performance"),
    ("error-handling", "Error Handling"),
    ("race-condition", "Race Condition"),
    ("resource-leak", "Resource Leak"),
    ("maintainability", "Refactor suggestion"),
    ("simplification", "Could be simpler"),
    ("style", "Style"),
    ("clarity", "Clarity"),
    ("configuration", "Configuration"),
    ("other", "Note"),
];

fn category(name: &str) -> (&'static str, &'static str) {
    CATEGORIES
        .into_iter()
        .find(|(id, _)| *id == name)
        .unwrap_or(("other", "Note"))
}

fn bold(line: Option<&str>) -> String {
    line.map(str::trim)
        .and_then(|s| s.strip_prefix("**")?.strip_suffix("**"))
        .unwrap_or_default()
        .to_owned()
}

/// The title of one of Mithrandiff's comments.
pub(crate) fn title(body: &str) -> String {
    bold(body.lines().nth(3))
}

/// Category, severity and title read back from a posted finding. Python's
/// learned rules group feedback by category.
pub(crate) fn metadata(t: &Thread) -> (&'static str, &'static str, String) {
    let label = bold(t.body.lines().next());
    let category = CATEGORIES
        .iter()
        .find(|(id, name)| match tag(&t.body) {
            Some((_, category)) => *id == category,
            None => *name == label,
        })
        .map_or("", |(id, _)| id);
    let severity = severity(&t.body)
        .and_then(|s| SEVERITIES.iter().find(|known| known.0 == s))
        .map_or("", |known| known.1);
    (category, severity, title(&t.body))
}

/// Folded, as it only matters to those who use it.
fn fix_prompt(prompt: &str) -> String {
    let prompt: String = prompt.trim().chars().take(4000).collect();
    // Longer than any fence inside.
    let ticks = prompt.split(|c| c != '`').map(str::len).max();
    let fence = "`".repeat(ticks.unwrap_or(0).max(2) + 1);
    format!(
        "\n\n<details>\n<summary>Prompt to fix it with an AI agent</summary>\n\n{fence}\n{prompt}\n{fence}\n\n</details>"
    )
}

fn inline(c: &Comment) -> Value {
    let (id, label) = category(&c.category);
    let (_, severity, badge, _) = SEVERITIES
        .iter()
        .find(|known| known.0 == c.severity)
        .expect("every severity is listed");
    // `title` reads the fourth line.
    let mut body = format!(
        "{FINDING}{severity} {id} -->\n{badge} **{label}**\n\n**{}**\n\n{}",
        c.title, c.body
    );
    let fences = body.lines().filter(|s| s.trim_start().starts_with("```"));
    // It must not swallow what follows.
    if fences.count() % 2 == 1 {
        body.push_str("\n```");
    }
    if let Some(suggestion) = &c.suggestion {
        let text = html_escape::decode_html_entities(suggestion);
        let mut lines: Vec<_> = text.lines().collect();
        if lines.first().is_some_and(|s| s.trim().starts_with("```")) {
            lines.remove(0);
        }
        if lines.last().is_some_and(|s| s.trim() == "```") {
            lines.pop();
        }
        if !lines.is_empty() && !lines.iter().any(|s| s.trim().starts_with("```")) {
            body.push_str(&format!("\n\n```suggestion\n{}\n```", lines.join("\n")));
        }
    }
    if let Some(prompt) = &c.agent_prompt {
        body.push_str(&fix_prompt(prompt));
    }
    let mut args =
        json!({"path":c.path,"body":body,"side":"RIGHT","line":c.end_line.unwrap_or(c.line)});
    if c.end_line.is_some() {
        args["start_line"] = json!(c.line);
        args["start_side"] = json!("RIGHT");
    }
    args
}

pub(crate) fn severity(body: &str) -> Option<Severity> {
    let known = match tag(body) {
        Some((severity, _)) => SEVERITIES.iter().find(|known| known.1 == severity),
        None => {
            let line = body.lines().nth(1)?.trim();
            SEVERITIES.iter().find(|known| known.3 == line)
        }
    };
    known.map(|known| known.0)
}

pub(crate) struct Review<'a> {
    /// Findings left after dropping those already open on GitHub.
    pub kept: Vec<&'a Comment>,
    /// The others.
    pub repeated: Vec<&'a Comment>,
    /// Path, line and problem of what a person should look at first: the
    /// model's choice, then whatever is still open from earlier.
    pub key_issues: Vec<(String, u64, String)>,
    /// Threads from earlier reviews that nobody resolved.
    pub open: usize,
    pub verdict: Verdict,
    pub basis: Basis,
    pub confidence: String,
    pub comments: Vec<Value>,
    pub summary: String,
}

/// What the score means for the check.
pub(crate) fn sentence(verdict: &Verdict, minimum: Option<Score>) -> String {
    match (verdict.score, minimum) {
        (Some(n), Some(m)) if verdict.gate_failed => {
            format!("Merge confidence {n}/5 is below the required {m}/5.")
        }
        (Some(n), _) => format!("Merge confidence {n}/5."),
        (None, Some(m)) => format!("Merge confidence unavailable (minimum {m}/5)."),
        _ => String::new(),
    }
}

impl<'a> Review<'a> {
    pub fn prepare(report: &'a Report, threads: Option<&[Thread]>, minimum: Option<Score>) -> Self {
        let outcome = &report.outcome;
        let skipped = outcome.skip_reason.is_some();
        let history_missing = threads.is_none();
        // GitHub marks a thread outdated when the code under it changed.
        let threads: Vec<_> = threads
            .unwrap_or_default()
            .iter()
            .filter(|t| !t.outdated)
            .collect();
        // The self-check may have lowered a warning this time.
        let same = |old: Option<Severity>, new: Severity| {
            old == Some(new) || (old, new) == (Some(Severity::Warning), Severity::Suggestion)
        };
        let (repeated, comments): (Vec<_>, Vec<_>) = outcome.comments.iter().partition(|c| {
            threads.iter().any(|t| {
                t.path == c.path
                    && t.line == c.end_line.unwrap_or(c.line)
                    && same(severity(&t.body), c.severity)
                    && !c.title.is_empty()
                    && t.body.lines().nth(3) == Some(format!("**{}**", c.title).as_str())
            })
        });
        let mut key_issues: Vec<(String, u64, String)> = vec![];
        let chosen = outcome.key_issues.iter();
        let chosen = chosen
            .filter(|k| comments.iter().any(|c| k.concerns(c)))
            .map(|k| (k.path.clone(), k.line, k.issue.clone()));
        let still = threads.iter().map(|t| {
            let title = metadata(t).2;
            let title = if title.is_empty() {
                "see the open thread".into()
            } else {
                title
            };
            let issue = format!("Still open from an earlier review: {title}");
            (t.path.clone(), t.line, issue)
        });
        for (path, line, issue) in chosen.chain(still) {
            if !key_issues.iter().any(|k| k.0 == path && k.1 == line) {
                let issue = issue.split_whitespace().collect::<Vec<_>>().join(" ");
                key_issues.push((path, line, issue.chars().take(300).collect()));
            }
        }
        let findings = Findings {
            initial: if history_missing {
                None
            } else {
                report.described.score
            },
            // The score is about what can go wrong.
            comments: comments
                .iter()
                .filter(|c| !c.is_simplification())
                .map(|c| c.severity)
                .collect(),
            open: threads.iter().filter_map(|t| severity(&t.body)).collect(),
            failed_chunk: outcome.failed_chunks > 0,
            security_failed: outcome.failed_security > 0,
            unverified: !outcome.unverified.is_empty(),
            skipped,
        };
        let mut verdict = findings.evaluate(minimum);
        let left_out = outcome.skipped_paths.len();
        let mut confidence = if skipped {
            String::new()
        } else {
            sentence(&verdict, minimum)
        };
        if left_out > 0 {
            // The score says nothing about files nobody read.
            verdict.gate_failed |= minimum.is_some();
            let files = if left_out == 1 {
                "file was"
            } else {
                "files were"
            };
            confidence +=
                &format!(" {left_out} {files} not reviewed because of the review limits.");
        }
        Self {
            key_issues,
            open: threads.len(),
            basis: findings.basis(),
            verdict,
            confidence: confidence.trim_start().to_owned(),
            comments: comments.iter().copied().map(inline).collect(),
            kept: comments,
            repeated,
            summary: outcome.summary.clone(),
        }
    }

    /// Findings that were not posted, for the dashboard.
    pub fn dropped(&self, report: &Report) -> Value {
        let show = |c: &Comment, by, reason: &str| {
            let severity = format!("{:?}", c.severity).to_lowercase();
            let body: String = c.body.chars().take(2000).collect();
            json!({"path":text(&c.path),"line":c.line,"severity":severity,
                "category":text(&c.category),"title":text(&c.title),"body":text(&body),
                "confidence":c.confidence,"found_by":c.found_by,"second_look":c.second_look,
                "self_check":text(&c.self_check),"by":by,"reason":text(reason)})
        };
        let dropped = report.outcome.dropped.iter();
        let dropped = dropped.map(|d| show(&d.comment, d.by, &d.reason));
        let repeated = self.repeated.iter();
        let repeated = repeated.map(|c| show(c, "open", "Still open from an earlier review"));
        dropped.chain(repeated).collect()
    }

    pub async fn post(&self, target: &Target<'_>) -> Receipt {
        let total = self.comments.len();
        let text = format!("### {MARK} Mithrandiff Review\n\n{}", self.summary);
        let forgejo = target.github.is_forgejo();
        let comments = if forgejo {
            self.comments
                .iter()
                .map(|c| json!({"path":c["path"],"body":c["body"],"new_position":c["line"]}))
                .collect()
        } else {
            json!(&self.comments)
        };
        let body = json!({"commit_id":target.sha,"event":"COMMENT","body":text.trim_end(),"comments":comments});
        match target.post("reviews", &body).await {
            Some(200..=299) => return Receipt::new(Delivery::Delivered, total, 0),
            Some(422) if total > 0 => {}
            Some(400..=499) => return Receipt::new(Delivery::Failed, 0, 0),
            _ => return Receipt::new(Delivery::Unknown, 0, total),
        }
        // Only a definitive validation rejection permits a second attempt.
        // Fall back to the individual comment endpoint, pinned to the same SHA.
        let mut posted = 0;
        for comment in &self.comments {
            // A missed synchronize event should not allow a long fallback
            // sequence to keep posting against an obsolete commit.
            let Ok(latest) = target.github.state(target.pr, target.token).await else {
                break;
            };
            if latest.head.sha != target.sha || latest.state != "open" || latest.merged {
                return Receipt::new(Delivery::Stale, posted, 0);
            }
            let mut item = comment.clone();
            item["commit_id"] = json!(target.sha);
            let status = if forgejo {
                let body = format!(
                    "`{}:{}`\n\n{}",
                    comment["path"].as_str().unwrap_or_default(),
                    comment["line"],
                    comment["body"].as_str().unwrap_or_default()
                );
                target.post_issue(&body).await
            } else {
                target.post("comments", &item).await
            };
            match status {
                Some(200..=299) => posted += 1,
                Some(422) => continue,
                Some(400..=499) => break,
                _ => return Receipt::new(Delivery::Unknown, posted, 1),
            }
        }
        let status = if posted == total {
            Delivery::Delivered
        } else if posted > 0 {
            Delivery::Partial
        } else {
            Delivery::Failed
        };
        Receipt::new(status, posted, 0)
    }
}

/// What GitHub confirmed. Findings neither delivered nor unknown failed.
pub(crate) struct Receipt {
    pub status: Delivery,
    pub delivered: usize,
    pub unknown: usize,
}

impl Receipt {
    pub fn new(status: Delivery, delivered: usize, unknown: usize) -> Self {
        Self {
            status,
            delivered,
            unknown,
        }
    }

    /// Python's versioned `outcome_json`. The dashboard validates the counts.
    /// Keep model output and provider errors out of it.
    pub fn outcome(&self, report: &Report, retained: usize, model: &Model) -> Value {
        let outcome = &report.outcome;
        let failed = retained - self.delivered - self.unknown;
        let status = if self.delivered == retained {
            "complete"
        } else if self.delivered > 0 {
            "partial"
        } else if self.unknown > 0 {
            "unknown"
        } else {
            "failed"
        };
        let coverage = if outcome.skip_reason.is_some() {
            "skipped"
        } else if outcome.failed_chunks + outcome.failed_security == 0 {
            "complete"
        } else if outcome.failed_chunks == outcome.total_chunks {
            "failed"
        } else {
            "incomplete"
        };
        let failures: Vec<_> = report
            .failures
            .iter()
            .take(20)
            .map(|f| {
                let paths: Vec<String> = f
                    .paths
                    .iter()
                    .take(8)
                    .map(|p| p.chars().take(256).collect())
                    .collect();
                json!({"stage":f.stage,"chunk":f.chunk,"paths":paths,"reason":f.reason,
                    "hops":null,"diagnostics":[]})
            })
            .collect();
        let failure_count = outcome.failed_chunks
            + outcome.failed_security
            + outcome.failed_quality
            + usize::from(outcome.failed_dependency);
        json!({
            "version":1,"drafted":outcome.comments.len() + outcome.dropped.len(),"retained":retained,"delivered":self.delivered,
            "failed":failed,"unknown":self.unknown,"status":status,"coverage":coverage,
            "delivery_error":matches!(self.status, Delivery::Failed | Delivery::Unknown),
            "diagnostics":{
                "review_model":model.name(),"fallback_model":model.fallback(),"api_style":"chat",
                "total_chunks":outcome.total_chunks,"failure_count":failure_count,
                "failures":failures,
            },
        })
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Delivery {
    Preview,
    Skipped,
    Delivered,
    Partial,
    Failed,
    Unknown,
    Stale,
}

pub(crate) struct Check {
    pub conclusion: &'static str,
    pub title: String,
    pub summary: String,
}

const FINISHED: (&str, &str, &str) = ("success", "Code Review Complete", "Review finished.");

impl Check {
    pub fn cancelled() -> Self {
        Self {
            conclusion: "cancelled",
            title: "Code Review Cancelled".into(),
            summary: "Review cancelled. Check the latest commit for the current review.".into(),
        }
    }
    pub fn failed() -> Self {
        Self {
            conclusion: "failure",
            title: "Code Review Failed".into(),
            summary: "The review could not complete.".into(),
        }
    }
    pub fn evaluate(
        report: &Report,
        review: &Review,
        delivery: Delivery,
        walkthrough: bool,
    ) -> Self {
        let outcome = &report.outcome;
        let skipped = outcome.skip_reason.is_some();
        let policy = match delivery {
            Delivery::Stale => return Self::cancelled(),
            _ if outcome.failed_chunks > 0 && outcome.failed_chunks == outcome.total_chunks => {
                ("failure", "Code Review Failed", "All review chunks failed.")
            }
            Delivery::Failed => (
                "failure",
                "Finding Delivery Failed",
                "GitHub rejected the findings.",
            ),
            Delivery::Partial => (
                "neutral",
                "Finding Delivery Incomplete",
                "Only some findings were posted.",
            ),
            Delivery::Unknown => (
                "neutral",
                "Finding Delivery Unconfirmed",
                "GitHub did not confirm delivery.",
            ),
            _ if outcome.failed_chunks > 0 => (
                "neutral",
                "Code Review Incomplete",
                "Part of the diff could not be reviewed.",
            ),
            _ if outcome.failed_security > 0 => (
                "neutral",
                "Code Review Incomplete",
                "The security pass failed.",
            ),
            _ if skipped => (
                "success",
                "Code Review Complete",
                "No files were selected for review.",
            ),
            _ if walkthrough && review.verdict.score.is_none() => (
                "neutral",
                "Code Review Completed with Warnings",
                "The walkthrough or open threads were unavailable.",
            ),
            _ => FINISHED,
        };
        Self::new(policy, &review.verdict, &review.confidence)
    }

    /// For a complete review whose score changed later.
    pub fn scored(verdict: &Verdict, minimum: Option<Score>) -> Self {
        Self::new(FINISHED, verdict, &sentence(verdict, minimum))
    }

    fn new(
        (mut conclusion, mut title, details): (&'static str, &str, &str),
        verdict: &Verdict,
        confidence: &str,
    ) -> Self {
        if verdict.gate_failed {
            if conclusion != "failure" {
                title = "Merge Confidence Check Failed";
            }
            conclusion = "failure";
        }
        // The merge box shows the title next to the check.
        let title = match verdict.score {
            Some(score) if conclusion == "success" || verdict.gate_failed => {
                format!("{title} · {score}/5")
            }
            _ => title.into(),
        };
        let summary = format!("{confidence} {details}").trim().to_owned();
        Self {
            conclusion,
            title,
            summary,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_back_findings_in_both_formats() {
        for (known, name, badge, old) in SEVERITIES {
            let new = format!("{FINDING}{name} security -->\n{badge} **Security issue**");
            for start in [new, format!("**Security issue**  \n{old}")] {
                let body = format!("{start}\n\n**Title**\n\nWhy");
                let thread = Thread {
                    body: body.clone(),
                    ..Thread::default()
                };
                assert_eq!(severity(&body), Some(known));
                assert_eq!(metadata(&thread), ("security", name, "Title".into()));
            }
        }
        assert_eq!(severity("A person's comment\n\nabout a Blocker"), None);
    }

    #[test]
    fn the_fix_prompt_cannot_leave_its_fence() {
        let folded = fix_prompt("Use:\n````\ny\n````\n</details>");
        assert!(folded.contains("\n\n`````\nUse:"));
        assert!(folded.ends_with("</details>\n`````\n\n</details>"));
    }
}
