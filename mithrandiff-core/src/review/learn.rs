//! Turn feedback on merged pull requests into rules for later reviews. The
//! thresholds and wording match Python's `feedback.py`, but most of the
//! findings must have been rejected too.
use super::{
    Message,
    findings::review_object,
    prompt::{REVIEW, redact},
};
use minijinja::{context, value::Serde};
use serde::Serialize;
use std::collections::BTreeMap;

const MIN_REJECTS_PER_DIR: usize = 3;
const MIN_REJECTS: usize = 5;
const MAX_COMMENTS: usize = 50;
const MAX_RULES: usize = 5;

/// A finding that somebody rejected, or that nobody did until the merge.
pub struct Judged {
    pub category: String,
    pub path: String,
    pub rejected: bool,
}

#[derive(Default)]
struct Count {
    rejected: usize,
    total: usize,
}

impl Count {
    fn add(&mut self, rejected: bool) {
        self.rejected += usize::from(rejected);
        self.total += 1;
    }

    /// A busy category collects rejections even if most of its findings are right.
    fn unwanted(&self, least: usize) -> bool {
        self.rejected >= least && self.rejected * 2 > self.total
    }
}

pub struct Suggestion {
    pub text: String,
    pub source: &'static str,
    pub category: String,
    pub pattern: String,
    pub samples: usize,
}

/// Rules that follow from counting rejected findings. Unlike Python, accepted
/// ones lead to none: "continue flagging this" tells the model nothing new.
pub fn patterns(events: &[Judged]) -> Vec<Suggestion> {
    let mut counts: BTreeMap<&str, (Count, BTreeMap<&str, Count>)> = BTreeMap::new();
    for event in events
        .iter()
        .filter(|e| !matches!(e.category.as_str(), "" | "unknown"))
    {
        let (all, by_dir) = counts.entry(&event.category).or_default();
        all.add(event.rejected);
        if let Some((dir, _)) = event.path.split_once('/') {
            by_dir.entry(dir).or_default().add(event.rejected);
        }
    }
    let mut rules = vec![];
    for (category, (all, by_dir)) in counts {
        let mut suggest = |text, pattern, samples| {
            rules.push(Suggestion {
                text,
                source: "reject_pattern",
                category: category.into(),
                pattern,
                samples,
            });
        };
        // A category-wide rule replaces narrower ones.
        if all.unwanted(MIN_REJECTS) {
            let rejected = all.rejected;
            suggest(
                format!(
                    "This team frequently rejects '{category}' suggestions ({rejected} rejections). Raise the bar significantly for this category — only flag clear, high-confidence issues."
                ),
                String::new(),
                rejected,
            );
            continue;
        }
        for (dir, count) in by_dir {
            if !dir.is_empty() && count.unwanted(MIN_REJECTS_PER_DIR) {
                let n = count.rejected;
                suggest(
                    format!(
                        "Avoid '{category}' comments on files in {dir}/ — this team has rejected {n} such suggestions."
                    ),
                    format!("{dir}/**"),
                    n,
                );
            }
        }
    }
    rules
}

#[derive(Serialize)]
pub struct HumanComment {
    pub path: String,
    pub line: i32,
    /// None if the deployment keeps names out of prompts.
    pub author: Option<String>,
    pub body: String,
}

/// A rule an admin already approved or rejected.
#[derive(Serialize)]
pub struct Decided {
    pub status: String,
    pub rule_text: String,
}

/// Ask for patterns in what people wrote, newest comments first. Older ones
/// are left out to fit the size in characters. Returns the number included,
/// or None if too few remain to show a pattern.
pub fn request(
    comments: &[HumanComment],
    decided: &[Decided],
    max_chars: usize,
) -> Option<(Vec<Message>, usize)> {
    let template = REVIEW.get_template("synthesize_feedback").unwrap();
    (2..=comments.len().min(MAX_COMMENTS))
        .rev()
        .find_map(|count| {
            let text = template
                .render(context!(
                    comments=>Serde(&comments[..count]), decided=>Serde(decided), max_rules=>MAX_RULES,
                ))
                .ok()?;
            (text.chars().count() <= max_chars).then(|| {
                let message = Message {
                    role: "user",
                    content: redact(&text),
                };
                (vec![message], count)
            })
        })
}

/// Rule texts and their evidence. None if the reply is unusable.
pub fn suggestions(reply: &str) -> Option<Vec<(String, usize)>> {
    let data = review_object(reply)?;
    let field = |v: &serde_json::Value| v.as_str().unwrap_or_default().trim().to_owned();
    Some(
        data["rules"]
            .as_array()?
            .iter()
            .take(MAX_RULES)
            .filter_map(|item| {
                let rule = field(&item["rule"]);
                let rationale = field(&item["rationale"]);
                let evidence = item["evidence_count"].as_u64().unwrap_or(0) as usize;
                match (rule.is_empty(), rationale.is_empty()) {
                    (true, _) => None,
                    (_, true) => Some((rule, evidence)),
                    _ => Some((format!("{rule} ({rationale})"), evidence)),
                }
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_most_findings_to_be_rejected() {
        let found = |counts: &[(&str, usize, usize)]| {
            let events: Vec<_> = counts
                .iter()
                .flat_map(|&(path, rejected, accepted)| {
                    (0..rejected + accepted).map(move |i| Judged {
                        category: "bug".into(),
                        path: path.into(),
                        rejected: i < rejected,
                    })
                })
                .collect();
            let rules = patterns(&events).into_iter();
            rules.map(|r| (r.pattern, r.samples)).collect::<Vec<_>>()
        };
        assert_eq!(found(&[("src/a.rs", 8, 14)]), []);
        assert_eq!(found(&[("src/a.rs", 5, 5)]), []);
        assert_eq!(found(&[("src/a.rs", 5, 4)]), [(String::new(), 5)]);
        // Unwanted in one folder only.
        let mixed = [("src/a.rs", 5, 1), ("ui/a.ts", 3, 20)];
        assert_eq!(found(&mixed), [("src/**".into(), 5)]);
    }

    #[test]
    fn drops_the_oldest_comments_to_fit() {
        let comments: Vec<_> = (0..60)
            .map(|i| HumanComment {
                path: "a.rs".into(),
                line: i,
                author: None,
                body: "x".repeat(1000),
            })
            .collect();
        assert_eq!(request(&comments, &[], 1_000_000).unwrap().1, 50);
        let (messages, count) = request(&comments, &[], 10_000).unwrap();
        let text = &messages[0].content;
        assert!(text.len() <= 10_000 && (5..10).contains(&count));
        assert!(text.contains("a.rs:0\n") && !text.contains("by @"));
        assert!(request(&comments, &[], 3000).is_none());
        assert!(request(&comments[..1], &[], 1_000_000).is_none());
    }
}
