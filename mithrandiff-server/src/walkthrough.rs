//! The comment that describes the whole pull request. Each review updates it.
use crate::{
    command::MARKER as REPLY,
    delivery::{MARK, Review, sentence, stars},
    model::Report,
};
use mithrandiff_core::{
    confidence::{Basis, Score, Severity, Verdict},
    links::Edge,
    review::Review as Options,
};
use serde::Deserialize;

/// Python looks for the same marker, so either server continues the comment.
const MARKER: &str = "<!-- mithrandiff-walkthrough -->";
/// What marks our comment. The second is from when the project was called Mira.
pub(crate) const MARKERS: [&str; 2] = [MARKER, "<!-- mira-walkthrough -->"];

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// The first few paths, and how many there are beyond these.
fn list(paths: &[String], shown: usize) -> String {
    let named: Vec<_> = paths.iter().take(shown).map(|p| format!("`{p}`")).collect();
    let more = match paths.len().saturating_sub(shown) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    named.join(", ") + &more
}

/// The label and the reason if the findings settled the score.
fn settled(basis: Basis) -> Option<(String, String)> {
    let earlier = |open| match open {
        0 => String::new(),
        n => format!(" ({n} still open from an earlier review)"),
    };
    let (label, reason) = match basis {
        Basis::Model | Basis::Incomplete => return None,
        Basis::Blockers { total, open } => (
            "Do not merge",
            format!(
                "Found {} that must be fixed before merge{}.",
                count(total, "blocker"),
                earlier(open)
            ),
        ),
        Basis::Warnings { total, open } => (
            "Needs review",
            format!(
                "Found {} that {} attention before merge{}.",
                count(total, "warning"),
                if total == 1 { "needs" } else { "need" },
                earlier(open)
            ),
        ),
        Basis::StillOpen(open) => (
            "Earlier findings still open",
            format!(
                "No new issues in this push; {} from an earlier review {} still open.",
                count(open, "warning"),
                if open == 1 { "is" } else { "are" }
            ),
        ),
        Basis::Unverified => (
            "No confirmed issues",
            "No confirmed issues; possible issues are listed below for a manual check.".into(),
        ),
        Basis::Clean => (
            "No issues to flag",
            "No issues found in the reviewed changes.".into(),
        ),
    };
    Some((label.into(), reason))
}

/// Why the review has its score. The model's own words only stand if the
/// findings did not settle it.
fn reason(report: &Report, basis: Basis, bot: &str) -> (String, String) {
    if basis == Basis::Incomplete {
        let outcome = &report.outcome;
        let (failed, total) = (outcome.failed_chunks, outcome.total_chunks);
        let what = match (failed, outcome.failed_security) {
            (0, _) => "The security pass did not complete".into(),
            (_, 0) => format!("{failed} of {total} review chunks failed"),
            _ => format!("{failed} of {total} review chunks and the security pass failed"),
        };
        (
            "Review incomplete".into(),
            // `review-rest` only covers failed review chunks.
            format!(
                "{what}, so findings may be missing. Comment `@{bot} {}` to retry.",
                if failed > 0 { "review-rest" } else { "review" }
            ),
        )
    } else {
        let own = &report.described;
        settled(basis).unwrap_or_else(|| (own.label.clone(), own.reason.clone()))
    }
}

/// The kind of box GitHub draws, and our verdict in it.
fn words(verdict: &Verdict, basis: Basis) -> (&'static str, &'static str) {
    let score = verdict.score.map_or(0, Score::get);
    match basis {
        _ if verdict.gate_failed || score <= 2 => ("CAUTION", "This shall not pass."),
        Basis::Incomplete => ("WARNING", "The watch is not over."),
        Basis::Warnings { .. } | Basis::StillOpen(_) => ("WARNING", "Tread carefully."),
        _ if score == 3 => ("WARNING", "Tread carefully."),
        _ if score == 4 => ("NOTE", "The way looks clear."),
        _ => ("TIP", "You may pass."),
    }
}

/// The box at the top, with the score and why it is that.
fn banner(
    verdict: &Verdict,
    basis: Basis,
    (label, reason): (String, String),
    confidence: &str,
    retry: &str,
) -> String {
    let (kind, words) = words(verdict, basis);
    let mut lines = vec![format!("[!{kind}]"), format!("**{words}**")];
    if let Some(score) = verdict.score {
        lines[1] += &format!(" Confidence: {score}/5 &nbsp;{}", stars(score));
        if !label.is_empty() {
            lines[1] += &format!("&nbsp; {label}");
        }
        if !reason.is_empty() {
            lines.extend([String::new(), reason]);
        }
    }
    if verdict.gate_failed {
        let failed = format!("**Merge confidence check failed.** {confidence}{retry}");
        lines.extend([String::new(), failed]);
    }
    let quoted = lines.iter().map(|l| format!("> {l}").trim_end().to_owned());
    quoted.collect::<Vec<_>>().join("\n")
}

const KEY_FILES: &str = "**Key files to review**";

/// The same walkthrough with another verdict. `own` are the model's words for its
/// score, and `done` tells which places need no look anymore.
pub(crate) fn rewrite(
    body: &str,
    verdict: &Verdict,
    basis: Basis,
    own: (String, String),
    minimum: Option<Score>,
    done: impl Fn(&str, u64) -> bool,
) -> String {
    let why = settled(basis).unwrap_or(own);
    let banner = banner(verdict, basis, why, &sentence(verdict, minimum), "");
    // `render` puts an empty line between all parts.
    let mut parts: Vec<_> = body.split("\n\n").map(str::to_owned).collect();
    if let Some(box_) = parts.iter_mut().find(|p| p.starts_with("> [!")) {
        *box_ = banner;
    }
    if let Some(at) = parts.iter().position(|p| p == KEY_FILES)
        && let Some(list) = parts.get_mut(at + 1)
    {
        let place = |line: &str| {
            let (place, _) = line.strip_prefix("- `")?.split_once("` — ")?;
            let (path, line) = place.rsplit_once(':')?;
            Some(done(path, line.parse().ok()?))
        };
        let left = list.lines().filter(|l| place(l) != Some(true));
        *list = left.collect::<Vec<_>>().join("\n");
        if list.is_empty() {
            parts.drain(at..at + 2);
        }
    }
    parts.join("\n\n")
}

/// What the model says about each file, by group.
fn files(report: &Report) -> Option<String> {
    const SHOWN: usize = 50;
    let cell = |text: &str| text.replace('|', "\\|");
    let changes: Vec<_> = report
        .described
        .changes
        .iter()
        // The model can name files that are not in the pull request.
        .filter(|f| report.outcome.total_paths.contains(&f.path))
        .collect();
    if changes.is_empty() {
        return None;
    }
    let mut rows = String::new();
    let mut group = "";
    for file in changes.iter().take(SHOWN) {
        if file.group != group {
            group = &file.group;
            rows += &format!("| **{}** | |\n", cell(group));
        }
        let kind = match &*file.kind {
            "ADDED" => " _(new)_",
            "DELETED" => " _(deleted)_",
            "RENAMED" => " _(renamed)_",
            _ => "",
        };
        let (path, what) = (cell(&file.path), cell(&file.description));
        rows += &format!("| `{path}`{kind} | {what} |\n");
    }
    if changes.len() > SHOWN {
        rows += &format!("| _…and {} more_ | |\n", changes.len() - SHOWN);
    }
    Some(format!(
        "<details>\n<summary><b>What changed</b> — {}</summary>\n\n| File | Change |\n|---|---|\n{rows}\n</details>",
        count(changes.len(), "file")
    ))
}

/// Titles stop at 80 characters, often inside a word.
fn whole_words(title: &str) -> String {
    match title.rsplit_once(' ') {
        Some((kept, _)) if title.chars().count() >= 80 => format!("{kept}…"),
        _ => title.into(),
    }
}

fn totals(report: &Report, review: &Review) -> String {
    let mut parts = vec![];
    let reviewed = report.outcome.reviewed_paths.len();
    if reviewed > 0 {
        parts.push(count(reviewed, "file") + " reviewed");
    }
    if !review.kept.is_empty() {
        let kinds: Vec<_> = [
            (Severity::Blocker, "🛑", "blocker"),
            (Severity::Warning, "⚠️", "warning"),
            (Severity::Suggestion, "💡", "suggestion"),
            (Severity::Nitpick, "💬", "nitpick"),
        ]
        .into_iter()
        .filter_map(|(severity, emoji, name)| {
            let n = review
                .kept
                .iter()
                .filter(|c| c.severity == severity)
                .count();
            (n > 0).then(|| format!("{emoji} {}", count(n, name)))
        })
        .collect();
        parts.push(format!(
            "{} ({})",
            count(review.kept.len(), "comment"),
            kinds.join(", ")
        ));
    }
    if review.open > 0 {
        parts.push(count(review.open, "unresolved thread"));
    }
    parts.join(" · ")
}

/// None if the model did not describe the pull request.
pub(crate) fn render(
    report: &Report,
    review: &Review,
    minimum: Option<Score>,
    options: &Options,
    dependents: &[Edge],
    bot: &str,
    commit: &str,
) -> Option<String> {
    let summary = report.described.summary.as_ref()?;
    let outcome = &report.outcome;
    let mut parts = vec![format!("{MARKER}\n## {MARK} Mithrandiff Walkthrough")];
    if review.verdict.score.is_some() || review.verdict.gate_failed {
        let retry = match (review.verdict.score, minimum) {
            (None, Some(_)) => format!(" Comment `@{bot} review` to retry."),
            _ => String::new(),
        };
        let why = reason(report, review.basis, bot);
        let confidence = &review.confidence;
        parts.push(banner(
            &review.verdict,
            review.basis,
            why,
            confidence,
            &retry,
        ));
    }
    parts.push(summary.clone());
    if !review.key_issues.is_empty() {
        let lines = review.key_issues.iter();
        let lines: Vec<_> = lines
            .map(|(path, line, issue)| format!("- `{path}:{line}` — {issue}"))
            .collect();
        parts.push(format!("{KEY_FILES}\n\n{}", lines.join("\n")));
    }
    if outcome.failed_chunks > 0 {
        parts.push(format!(
            "> ⚠️ **Review incomplete: {} of {} failed.** No findings were returned for {}. Comment `@{bot} review-rest` to retry.",
            outcome.failed_chunks,
            count(outcome.total_chunks, "chunk"),
            list(&outcome.failed_paths, 8),
        ));
    }
    if outcome.failed_security > 0 {
        let failed = report.failures.iter().filter(|f| f.stage == "security");
        let mut paths: Vec<_> = failed.flat_map(|f| f.paths.clone()).collect();
        paths.sort();
        paths.dedup();
        parts.push(format!(
            "> ⚠️ **Security review incomplete:** the security pass failed for {}. Security findings may be missing from this review.",
            list(&paths, 6)
        ));
    }
    parts.extend(files(report));
    if options.walkthrough_sequence_diagram
        && let Some(diagram) = &report.described.diagram
    {
        parts.push(format!(
            "<details>\n<summary><b>How it fits together</b></summary>\n\n```mermaid\n{diagram}\n```\n\n</details>"
        ));
    }
    let unverified = &outcome.unverified;
    if !unverified.is_empty() {
        let mut lines: Vec<_> = unverified
            .iter()
            .take(5)
            .map(|c| format!("- `{}:{}` — {}", c.path, c.line, whole_words(&c.title)))
            .collect();
        if unverified.len() > 5 {
            lines.push(format!("- _…and {} more_", unverified.len() - 5));
        }
        parts.push(format!(
            "<details>\n<summary><b>Worth a look (not verified)</b> — {}</summary>\n\n_Possible issues Mithrandiff's self-check could not confirm, or that are not on a changed line. Not posted as comments; check them yourself._\n\n{}\n\n</details>",
            unverified.len(),
            lines.join("\n")
        ));
    }
    if options.blast_radius && !dependents.is_empty() {
        let repos = match dependents.len() {
            1 => "repository",
            _ => "repositories",
        };
        let total: usize = dependents.iter().map(|edge| edge.refs.len()).sum();
        let mut lines = vec![format!(
            "> **Blast Radius** — {} dependent {repos}, {total} total references\n>",
            dependents.len()
        )];
        lines.extend(dependents.iter().take(20).map(|edge| {
            let refs = count(edge.refs.len(), "reference");
            format!("> `{}` — {refs}", edge.source)
        }));
        if dependents.len() > 20 {
            lines.push(format!("> _…and {} more_", dependents.len() - 20));
        }
        parts.push(lines.join("\n"));
    }
    let skipped = &outcome.skipped_paths;
    if !skipped.is_empty() {
        let mut lines: Vec<_> = skipped.iter().take(8).map(|p| format!("- `{p}`")).collect();
        if skipped.len() > 8 {
            lines.push(format!("- _…and {} more_", skipped.len() - 8));
        }
        parts.push(format!(
            "---\n\n### 📋 Reviewed {} of {} files\n\nThis PR is large enough that some files were skipped to keep the review focused on the highest-priority changes. To review the rest, comment `@{bot} review-rest` on this PR.\n\n**Skipped:**\n{}",
            outcome.reviewed_paths.len(),
            outcome.total_paths.len(),
            lines.join("\n")
        ));
    }
    let mut footer = vec![];
    if !commit.is_empty() {
        // GitHub shortens it and makes it a link.
        footer.push(format!("Last reviewed commit: {commit}"));
    }
    footer.extend(Some(totals(report, review)).filter(|s| !s.is_empty()));
    footer.push(format!("`@{bot} help` lists the commands"));
    parts.push(format!(
        "---\n{}<br>_Bugs shall not pass._",
        footer.join(" · ")
    ));
    // With a personal token, Mithrandiff's comments look like they came from a user.
    parts.push(REPLY.into());
    Some(parts.join("\n\n"))
}

/// How `review.pr_summary` changes the pull request's description.
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    #[default]
    Disable,
    /// Keep what the author wrote and add a marked block, or update it.
    Append,
    Replace,
}

const START: &str = "<!-- mithrandiff-pr-summary-start -->";
const END: &str = "<!-- mithrandiff-pr-summary-end -->";
/// The second pair is from when the project was called Mira.
const BLOCKS: [(&str, &str); 2] = [
    (START, END),
    (
        "<!-- mira-pr-summary-start -->",
        "<!-- mira-pr-summary-end -->",
    ),
];

/// The text before and after our block.
fn around(body: &str) -> Option<(&str, &str)> {
    BLOCKS.iter().find_map(|(start, end)| {
        let (before, rest) = body.split_once(start)?;
        Some((before.trim_end(), rest.split_once(end)?.1.trim()))
    })
}

/// What the author wrote. Our own notes must not shape the next review.
pub(crate) fn authored(body: &str) -> String {
    match around(body) {
        Some((before, after)) => format!("{before}\n\n{after}").trim().into(),
        None => body.into(),
    }
}

/// The new description with these release notes.
pub(crate) fn describe(body: &str, notes: &str, mode: Mode) -> String {
    let mut notes = notes.to_owned();
    for (start, end) in BLOCKS {
        notes = notes.replace(start, "").replace(end, "");
    }
    let block = format!(
        "{START}\n## Summary by Mithrandiff\n\n{}\n{END}",
        notes.trim()
    );
    if mode == Mode::Replace {
        return block;
    }
    let (before, after) = around(body).unwrap_or((body.trim_end(), ""));
    [before, &block, after]
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}
