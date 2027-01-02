use super::{Config, DATA, Pass, critique, diff::File};
use crate::confidence::Severity;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::LazyLock;

pub(super) fn severity(name: &str) -> Severity {
    match name.trim().to_ascii_lowercase().as_str() {
        "error" | "critical" | "blocker" => Severity::Blocker,
        "warning" | "warn" => Severity::Warning,
        "nitpick" | "nit" | "style" => Severity::Nitpick,
        _ => Severity::Suggestion,
    }
}

fn mentions(text: &str, list: &[String]) -> bool {
    list.iter().any(|kw| text.contains(kw))
}

fn exploitable(text: &str) -> bool {
    static SPECIAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(rce|csrf|ssrf)\b").unwrap());
    mentions(text, &DATA.exploitable) || SPECIAL.is_match(text)
}

/// Plain defects the security pass noticed keep their category. Anything else
/// it reports is a security finding, whatever the model called it.
fn is_security(category: &str, text: &str) -> bool {
    let text = text.to_lowercase();
    !matches!(
        category,
        "bug"
            | "error-handling"
            | "race-condition"
            | "resource-leak"
            | "performance"
            | "configuration"
    ) || exploitable(&text)
        || mentions(&text, &DATA.security)
}

/// Whether others should not read this before it is fixed. The model may call a hole a bug.
pub fn sensitive(category: &str, text: &str) -> bool {
    let text = text.to_lowercase();
    category.trim().eq_ignore_ascii_case("security")
        || exploitable(&text)
        || mentions(&text, &DATA.security)
}

fn classify(level: Severity, category: &str, text: &str) -> Severity {
    let text = text.to_lowercase();
    if exploitable(&text) {
        Severity::Blocker
    } else if category == "security" || mentions(&text, &DATA.security) {
        Severity::Warning
    } else if category == "style"
        || (mentions(&text, &DATA.style)
            && !["bug", "error", "crash", "security", "vulnerability"]
                .iter()
                .any(|kw| text.contains(kw)))
    {
        Severity::Nitpick
    } else {
        level
    }
}

#[derive(Deserialize)]
struct Draft {
    path: String,
    line: i64,
    end_line: Option<i64>,
    #[serde(default)]
    severity: String,
    #[serde(default = "other")]
    category: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default = "half")]
    confidence: f64,
    suggestion: Option<String>,
    #[serde(default)]
    existing_code: String,
    agent_prompt: Option<String>,
    /// Set by us, on what the second look adds.
    #[serde(default)]
    second_look: bool,
}
/// Category of what the quality pass finds.
const SIMPLIFICATION: &str = "simplification";
/// How many of them one review posts.
pub(super) const SIMPLIFICATIONS: usize = 3;

fn other() -> String {
    "other".to_string()
}
fn half() -> f64 {
    0.5
}

#[derive(Clone, Serialize, Debug)]
pub struct Comment {
    pub path: String,
    pub line: u64,
    pub end_line: Option<u64>,
    pub severity: Severity,
    pub category: String,
    pub title: String,
    pub body: String,
    pub confidence: f64,
    pub suggestion: Option<String>,
    /// How a coding agent can fix it.
    #[serde(skip)]
    pub agent_prompt: Option<String>,
    /// Quote and diff for the self-check. Never published.
    #[serde(skip)]
    pub(super) evidence: String,
    /// Found without a model, so the self-check must not drop it.
    #[serde(skip)]
    pub(super) certain: bool,
    /// The second look added it.
    #[serde(skip)]
    pub second_look: bool,
    /// The pass that found it, or `scan` without a model.
    #[serde(skip)]
    pub found_by: &'static str,
    /// The grade and reason of the self-check, if it gave any.
    #[serde(skip)]
    pub self_check: String,
}

/// A finding that is not posted.
#[derive(Clone, Debug)]
pub struct Dropped {
    pub comment: Comment,
    /// What stopped it: `diff`, `severity`, `confidence`, `duplicate`, `limit` or
    /// `self_check`.
    pub by: &'static str,
    /// For people.
    pub reason: String,
}

impl Comment {
    /// Whether it only says that working code could be smaller.
    pub fn is_simplification(&self) -> bool {
        self.category == SIMPLIFICATION && self.severity <= Severity::Suggestion
    }

    /// Whether it matters less if it hardly ever happens. Losing data once is enough for a
    /// blocker, and an attacker does not wait for chance.
    pub(super) fn can_be_rare(&self) -> bool {
        self.severity == Severity::Warning
            && self.category != SIMPLIFICATION
            && !sensitive(&self.category, &format!("{} {}", self.title, self.body))
    }
}

impl Dropped {
    pub(super) fn new(comment: Comment, by: &'static str, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            comment,
            by,
            reason,
        }
    }
}

pub(super) fn secret(path: &str, line: u64, label: &str) -> Comment {
    let title = format!("Hardcoded {label} in diff");
    let body = format!(
        "Deterministic scan found a {label} on the added line. Rotate/remove this key and move it to a secret store. Confidence 0.9."
    );
    Comment {
        path: path.into(),
        line,
        end_line: None,
        severity: Severity::Blocker,
        category: "security".into(),
        title,
        body,
        confidence: 0.9,
        suggestion: None,
        agent_prompt: None,
        evidence: String::new(),
        certain: true,
        second_look: false,
        found_by: "scan",
        self_check: String::new(),
    }
}

fn cited(file: &File, quote: &str) -> bool {
    let quote = quote.trim();
    if quote.is_empty() {
        return true;
    }
    let mut views = [vec![], vec![], vec![]];
    for line in file
        .hunks
        .iter()
        .flat_map(|h| h.text.lines())
        .filter(|s| !s.starts_with("@@"))
    {
        let body = line.strip_prefix(['+', '-', ' ']).unwrap_or(line);
        views[0].push(body);
        if !line.starts_with('-') {
            views[1].push(body);
        }
        if !line.starts_with('+') {
            views[2].push(body);
        }
    }
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let needle = squash(quote);
    if views
        .iter()
        .any(|lines| squash(&lines.join("\n")).contains(&needle))
    {
        return true;
    }
    let mut anchors = quote
        .lines()
        .map(str::trim)
        .filter(|s| s.chars().count() >= 12)
        .peekable();
    anchors.peek().is_some() && anchors.all(|s| views[0].iter().any(|l| l.trim() == s))
}

/// Earlier findings are recognised by their title, which must be one line for that.
fn heading(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    title.chars().take(80).collect()
}

const OUTSIDE: &str = "The line is not in the diff";

impl Draft {
    /// One finding of a reply, or None if it is unusable. Some models write null
    /// for what they leave out, or the confidence in percent.
    fn read(mut value: serde_json::Value) -> Option<Self> {
        value.as_object_mut()?.retain(|_, field| !field.is_null());
        let mut draft: Self = serde_json::from_value(value).ok()?;
        if draft.confidence > 1.0 {
            draft.confidence /= 100.0;
        }
        (0.0..=1.0).contains(&draft.confidence).then_some(draft)
    }

    /// As the model wrote it, for a place the diff does not have.
    fn misplaced(self, reason: &str, pass: Pass) -> Box<Dropped> {
        let comment = Comment {
            path: self.path,
            line: self.line.try_into().unwrap_or_default(),
            end_line: None,
            severity: severity(&self.severity),
            category: self.category,
            title: heading(&self.title),
            body: self.body,
            confidence: self.confidence,
            suggestion: None,
            agent_prompt: None,
            evidence: String::new(),
            certain: false,
            second_look: self.second_look,
            found_by: pass.name(),
            self_check: String::new(),
        };
        Box::new(Dropped::new(comment, "diff", reason))
    }

    fn locate(self, files: &[File], pass: Pass) -> Result<Comment, Box<Dropped>> {
        let Some(file) = files.iter().find(|f| f.path == self.path) else {
            return Err(self.misplaced("The file is not in this part of the diff", pass));
        };
        if self
            .suggestion
            .as_ref()
            .is_some_and(|s| !s.is_empty() && self.body.trim().is_empty())
        {
            return Err(self.misplaced("It suggests a change without saying why", pass));
        }
        if self.line < 1 {
            return Err(self.misplaced(OUTSIDE, pass));
        }
        let mut line = self.line as u64;
        let mut end_line = self
            .end_line
            .filter(|&end| end > self.line)
            .map(|x| x as u64);
        let ranges = file
            .hunks
            .iter()
            .map(|h| (h.start, h.start + h.length.saturating_sub(1)));
        if !ranges
            .clone()
            .any(|(start, end)| (start..=end).contains(&line))
        {
            let nearest = ranges
                .flat_map(|(start, end)| [start, end])
                .min_by_key(|n| n.abs_diff(line))
                .filter(|&n| n != 0 && n.abs_diff(line) <= 5);
            let Some(nearest) = nearest else {
                return Err(self.misplaced(OUTSIDE, pass));
            };
            line = nearest;
            end_line = None;
        }
        let suggestion = self.suggestion.filter(|s| {
            self.existing_code.is_empty()
                || (self.existing_code.trim() != s.trim() && cited(file, &self.existing_code))
        });
        let title = heading(&self.title);
        let text = format!("{} {}", title, self.body);
        let category = match pass {
            Pass::Security if is_security(&self.category, &text) => "security".into(),
            Pass::Quality => SIMPLIFICATION.into(),
            Pass::Dependency => "dependency".into(),
            _ => self.category,
        };
        let severity = match pass {
            // Never more, as working code must not hold up a merge.
            Pass::Quality => Severity::Suggestion,
            _ => classify(severity(&self.severity), &category, &text),
        };
        Ok(Comment {
            evidence: critique::evidence(file, &self.existing_code, line, end_line),
            certain: false,
            second_look: self.second_look,
            found_by: pass.name(),
            self_check: String::new(),
            path: self.path,
            line,
            end_line,
            severity,
            category,
            title,
            body: self.body,
            confidence: self.confidence,
            suggestion,
            agent_prompt: self.agent_prompt.filter(|s| !s.trim().is_empty()),
        })
    }
}

/// Drop a leading reasoning block. None if it never ends.
pub fn without_thoughts(text: &str) -> Option<&str> {
    let text = text.trim();
    if text.starts_with("<think>") {
        Some(text.split_once("</think>")?.1.trim())
    } else {
        Some(text)
    }
}

/// Decode common local-model wrappers before checking the response schema.
pub fn review_object(text: &str) -> Option<serde_json::Value> {
    let mut text = without_thoughts(text)?;
    if text.starts_with("```") {
        text = text.split_once('\n')?.1.strip_suffix("```")?.trim();
    }
    let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
    let object = value.as_object_mut()?;
    if let Some(raw) = object.get_mut("comments")
        && let Some(s) = raw.as_str()
    {
        *raw = serde_json::from_str(s).ok()?;
    }
    Some(value)
}

/// A finding the model considers most critical.
#[derive(Clone, Deserialize)]
pub struct KeyIssue {
    pub issue: String,
    pub path: String,
    pub line: u64,
}

impl KeyIssue {
    /// Whether a finding is still there for it. The model sometimes gives the
    /// line of the function instead.
    pub fn concerns(&self, c: &Comment) -> bool {
        let lines = c.line.saturating_sub(3)..=c.end_line.unwrap_or(c.line) + 3;
        c.path == self.path && lines.contains(&self.line)
    }
}

#[derive(Default)]
pub(super) struct Parsed {
    pub comments: Vec<Comment>,
    pub dropped: Vec<Dropped>,
    /// Those of `dropped` about another line of a changed file. GitHub takes no
    /// comments there.
    pub outside: Vec<Comment>,
    pub key_issues: Vec<KeyIssue>,
    pub summary: String,
}

pub(super) fn parse(text: &str, files: &[File], pass: Pass) -> Option<Parsed> {
    #[derive(Deserialize)]
    struct Response {
        #[serde(default)]
        comments: Vec<serde_json::Value>,
        #[serde(default)]
        key_issues: serde_json::Value,
        #[serde(default)]
        summary: String,
    }
    let mut value = review_object(text)?;
    // Some models write null for what they leave out.
    value.as_object_mut()?.retain(|_, field| !field.is_null());
    let result: Response = serde_json::from_value(value).ok()?;
    // One unusable finding must not cost the others.
    let written = result.comments.len();
    let drafts: Vec<_> = result
        .comments
        .into_iter()
        .filter_map(Draft::read)
        .collect();
    if drafts.is_empty() && written > 0 {
        return None;
    }
    // These are optional, so a malformed one must not fail the review.
    let issues = result.key_issues.as_array().into_iter().flatten();
    let mut parsed = Parsed {
        key_issues: issues
            .filter_map(|issue| KeyIssue::deserialize(issue).ok())
            .collect(),
        summary: result.summary,
        ..Parsed::default()
    };
    for draft in drafts {
        match draft.locate(files, pass) {
            Ok(comment) => parsed.comments.push(comment),
            Err(dropped) => {
                let line = dropped.comment.line;
                if dropped.reason == OUTSIDE && line > 0 && pass != Pass::Quality {
                    parsed.outside.push(dropped.comment.clone());
                }
                parsed.dropped.push(*dropped);
            }
        }
    }
    Some(parsed)
}

fn similarity(a: &str, b: &str, identifiers: bool) -> f64 {
    fn tokens(s: &str, identifiers: bool) -> HashSet<&str> {
        if identifiers {
            s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            s.split_whitespace().collect()
        }
    }
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    let (a, b) = (tokens(&a, identifiers), tokens(&b, identifiers));
    if a.len().min(b.len()) < if identifiers { 8 } else { 1 } {
        return 0.0;
    }
    a.intersection(&b).count() as f64 / a.union(&b).count() as f64
}

pub(super) fn duplicate(a: &Comment, b: &Comment) -> bool {
    // Their wording is a template, so two packages or two keys look alike.
    if a.certain && b.certain {
        return (&a.path, a.line) == (&b.path, b.line);
    }
    let title = similarity(&a.title, &b.title, false);
    if a.path != b.path {
        return title >= 0.8 && similarity(&a.body, &b.body, false) >= 0.5;
    }
    let end_a = a.end_line.unwrap_or(a.line);
    let end_b = b.end_line.unwrap_or(b.line);
    if a.category == b.category {
        if (a.line, end_a) == (b.line, end_b) {
            return true;
        }
        if a.line.abs_diff(b.line) <= 3
            && similarity(
                &format!("{} {}", a.title, a.body),
                &format!("{} {}", b.title, b.body),
                true,
            ) >= 0.25
        {
            return true;
        }
    }
    title >= 0.6 || (title >= 0.2 && a.line <= end_b && b.line <= end_a)
}

/// The most severe first, then the surest.
pub(super) fn by_importance(a: &Comment, b: &Comment) -> std::cmp::Ordering {
    b.severity
        .cmp(&a.severity)
        .then_with(|| b.confidence.total_cmp(&a.confidence))
}

/// The least severe findings a review posts.
pub(super) fn minimum(config: &Config) -> Severity {
    let minimum = severity(&config.filter.min_severity);
    match config.round {
        0 | 1 => minimum,
        _ => minimum.max(Severity::Warning),
    }
}

/// What to post, and the rest.
pub(super) fn filter(comments: Vec<Comment>, config: &Config) -> (Vec<Comment>, Vec<Dropped>) {
    let filter = &config.filter;
    let mut floor = filter.confidence_threshold;
    let minimum = minimum(config);
    if config.round >= 2 {
        floor = floor.max(if config.round >= 3 { 0.85 } else { 0.8 });
    }
    let mut dropped = vec![];
    let (mut comments, weak): (Vec<_>, Vec<_>) =
        comments.into_iter().partition(|c| c.severity >= minimum);
    for c in weak {
        dropped.push(Dropped::new(c, "severity", "Below the minimum severity"));
    }
    let needed = |c: &Comment| {
        let own = filter.category_confidence_thresholds.get(&c.category);
        floor.max(own.copied().unwrap_or_default())
    };
    for c in comments.extract_if(.., |c| c.confidence < needed(c)) {
        let reason = format!("Confidence {:.2} is below {:.2}", c.confidence, needed(&c));
        dropped.push(Dropped::new(c, "confidence", reason));
    }
    comments.sort_by(by_importance);
    let mut retained: Vec<Comment> = vec![];
    let mut remaining = filter.max_comments;
    let mut simpler = 0;
    for c in comments {
        if c.severity < Severity::Warning && remaining == 0 {
            dropped.push(Dropped::new(c, "limit", "Over the maximum of comments"));
            continue;
        }
        if let Some(prev) = retained.iter_mut().find(|prev| duplicate(&c, prev)) {
            prev.certain |= c.certain;
            let reason = format!("Same as {}:{} {}", prev.path, prev.line, prev.title);
            dropped.push(Dropped::new(c, "duplicate", reason));
        } else if c.is_simplification() && simpler == SIMPLIFICATIONS {
            dropped.push(Dropped::new(
                c,
                "limit",
                "Over the maximum of simplifications",
            ));
        } else {
            simpler += usize::from(c.is_simplification());
            if c.severity < Severity::Warning {
                remaining -= 1
            }
            retained.push(c);
        }
    }
    (retained, dropped)
}
