//! Ask whether findings from earlier reviews are fixed. The prompt is close to
//! Python's `verify_fixes.py`, but shows more of the findings and files, and asks for each
//! finding on its own.
use super::{Message, findings::review_object, prompt::redact};

/// A fix can be far from its finding, so only longer files are cut.
const FULL_FILE_LINES: usize = 2000;
const CONTEXT_LINES: usize = 50;

const SYSTEM: &str = "You are verifying whether code review issues have been fixed.

For each issue below, you will see the current file content (full or relevant sections) with line numbers, and a list of previously flagged issues.

For each issue:
1. Look at the referenced line number in the current code.
2. Check if the EXACT problematic code pattern described in the issue is still present at or near that line. The fix can also be elsewhere in the code shown, such as in a caller.
3. Mark as fixed (true) if ANY of these apply:
   - The problematic pattern has been removed or replaced.
   - The issue description does not match the actual code (i.e. the issue was wrong or outdated).
   - The code at the referenced location has changed such that the concern no longer applies.
4. Mark as not fixed (false) ONLY if the exact problematic pattern described in the issue is still clearly present.

Issues tagged [OUTDATED] have been flagged by GitHub as having changed code around them — these are very likely fixed.

Respond with ONLY the JSON object below, no other text:
{\"results\": [{\"id\": \"<thread_id>\", \"fixed\": true/false}, ...]}";

pub struct Issue {
    pub id: String,
    /// Zero if GitHub no longer knows the location.
    pub line: u64,
    pub outdated: bool,
    pub body: String,
}

pub struct FileIssues {
    pub path: String,
    pub content: String,
    pub issues: Vec<Issue>,
}

/// One model call about one thread.
pub struct Request {
    pub messages: Vec<Message>,
    pub id: String,
}

fn numbered(lines: &[&str], start: usize, end: usize) -> String {
    let width = lines.len().to_string().len();
    (start..end)
        .map(|i| format!("{:>width$}| {}", i + 1, lines[i]))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The title and explanation without the badge, suggestion and agent prompt. Not cut, as
/// the example that shows the problem is often at the end.
fn description(body: &str) -> String {
    let mut text = body;
    for marker in ["**Suggested fix:**", "```suggestion", "<details>"] {
        if let Some((before, _)) = text.split_once(marker) {
            text = before;
        }
    }
    let text = text.replace("**", "");
    let mut paragraphs: Vec<_> = text
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if paragraphs.len() > 1
        && (paragraphs[0].starts_with("<!--") || paragraphs[0].chars().count() < 80)
    {
        paragraphs.remove(0);
    }
    paragraphs.join(" ")
}

fn render(path: &str, content: &str, issue: &Issue) -> String {
    let place = if issue.line > 0 {
        format!("Line {}", issue.line)
    } else {
        "Location unknown (outdated comment)".into()
    };
    let tag = if issue.outdated {
        " [OUTDATED — code has changed]"
    } else {
        ""
    };
    // The file comes first, so that a server can reuse what it read for the next issue.
    redact(&format!(
        "File: {path}\n```\n{content}\n```\n\nIssues to verify in this file:\n1. (id: \"{}\") {place}{tag}: {}",
        issue.id,
        description(&issue.body)
    ))
}

/// One request for each issue, so that the model looks at nothing else. An issue that does
/// not fit even with only the lines around it is left out, so its thread stays open.
pub fn requests(
    files: &[FileIssues],
    context_tokens: usize,
    count: impl Fn(&str) -> usize,
) -> Vec<Request> {
    let limit = context_tokens.saturating_sub(2000);
    let mut requests = vec![];
    for file in files {
        let lines: Vec<_> = file.content.lines().collect();
        let whole = std::cell::LazyCell::new(|| numbered(&lines, 0, lines.len()));
        for issue in &file.issues {
            let located = issue.line > 0;
            let around = || {
                let at = (issue.line as usize).saturating_sub(1).min(lines.len());
                let end = (at + CONTEXT_LINES + 1).min(lines.len());
                let window = numbered(&lines, at.saturating_sub(CONTEXT_LINES), end);
                render(&file.path, &window, issue)
            };
            let mut text = if lines.len() <= FULL_FILE_LINES || !located {
                render(&file.path, &whole, issue)
            } else {
                around()
            };
            if count(&text) > limit && located {
                text = around();
            }
            if count(&text) > limit {
                continue;
            }
            requests.push(Request {
                messages: vec![
                    Message {
                        role: "system",
                        content: SYSTEM.into(),
                    },
                    Message {
                        role: "user",
                        content: text,
                    },
                ],
                id: issue.id.clone(),
            });
        }
    }
    requests
}

impl Request {
    /// Whether the thread is confirmed as fixed, or None without a usable answer. File
    /// content is untrusted and could persuade the model to name other threads.
    pub fn fixed(&self, reply: &str) -> Option<bool> {
        let data = review_object(reply)?;
        let mut results = data["results"].as_array()?.iter();
        Some(results.any(|entry| entry["fixed"] == true && entry["id"] == self.id.as_str()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, lines: usize, at: &[u64]) -> FileIssues {
        FileIssues {
            path: path.into(),
            content: (1..=lines).map(|i| format!("code {i}\n")).collect(),
            issues: at
                .iter()
                .map(|&line| Issue {
                    id: format!("{path}:{line}"),
                    line,
                    outdated: false,
                    body: "**Bug**  \n⚠️ Warning\n\n**Title**\n\nWhy".into(),
                })
                .collect(),
        }
    }

    #[test]
    fn describes_a_finding_without_its_badge() {
        let url = "https://example.com/".repeat(5);
        for start in [
            "**Bug**  \n⚠️ Warning".to_owned(),
            format!("<!-- mithrandiff:finding warning bug -->\n![Warning]({url}) **Bug**"),
        ] {
            let body = format!("{start}\n\n**Title**\n\nWhy");
            assert_eq!(description(&body), "Title Why");
        }
    }

    #[test]
    fn asks_for_each_issue_and_leaves_out_what_does_not_fit() {
        let count = |s: &str| s.chars().count() / 4;
        let files = [
            file("a", 20, &[1, 2]),
            file("huge", 40_000, &[0]),
            file("long", 5000, &[4000, 9999]),
        ];
        let calls = requests(&files, 100_000, count);
        let ids: Vec<_> = calls.iter().map(|c| &*c.id).collect();
        assert_eq!(ids, ["a:1", "a:2", "long:4000", "long:9999"]);
        assert!(!calls[0].messages[1].content.contains("a:2"));
        let text = &calls[2].messages[1].content;
        assert!(text.contains("3950| code 3950") && text.contains("4050| code 4050"));
        assert!(!text.contains("4051| ") && !text.contains("3949| "));

        let calls = requests(&files, 2500, count);
        let ids: Vec<_> = calls.iter().map(|c| &*c.id).collect();
        assert_eq!(ids, ["a:1", "a:2", "long:4000", "long:9999"]);
        assert!(requests(&files, 0, count).is_empty());
    }

    #[test]
    fn shows_whole_findings_and_files() {
        let mut files = [file("a", 2000, &[200])];
        files[0].issues[0].body += &" word".repeat(1000);
        files[0].issues[0].body += " Example";
        let text = &requests(&files, 100_000, |_| 0)[0].messages[1].content;
        assert!(text.contains("2000| code 2000") && text.ends_with("Example"));
        // Only the lines around it if the file does not fit.
        let calls = requests(&files, 5000, |s| s.chars().count() / 4);
        let text = &calls[0].messages[1].content;
        assert!(!text.contains("2000| code 2000") && text.ends_with("Example"));
    }

    #[test]
    fn accepts_only_its_own_id_marked_exactly_true() {
        let calls = requests(&[file("a", 3, &[1, 2, 3])], 100_000, |_| 0);
        let reply = r#"{"results":[{"id":"a:1","fixed":true},{"id":"a:2","fixed":"true"},
            {"id":"other","fixed":true},7]}"#;
        let fixed: Vec<_> = calls.iter().map(|call| call.fixed(reply)).collect();
        assert_eq!(fixed, [Some(true), Some(false), Some(false)]);
        assert_eq!(calls[0].fixed("all fixed"), None);
        assert_eq!(calls[0].fixed("{}"), None);
    }
}
