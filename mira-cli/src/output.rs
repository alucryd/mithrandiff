//! Prints a review as Python does.
use clap::ValueEnum;
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::io::{self, Write as _};

#[derive(Clone, ValueEnum)]
pub enum Format {
    Text,
    Json,
}

pub fn print(result: &Value, format: &Format) -> Result<(), &'static str> {
    let text = match format {
        Format::Text => text(result),
        Format::Json => {
            let result = json!({
                "summary":result["summary"],
                "walkthrough":result["walkthrough"],
                "comments":result["comments"],
                "reviewed_files":result["reviewed_files"],
                "token_usage":result["token_usage"],
            });
            serde_json::to_string_pretty(&result).map_err(|_| "cannot write JSON")?
        }
    };
    write(&text)
}

pub fn write(text: &str) -> Result<(), &'static str> {
    writeln!(io::stdout().lock(), "{text}").map_err(|_| "cannot write the result")
}

/// Which past findings came back, for each case and in total.
pub fn bench(result: &Value, format: &Format) -> Result<(), &'static str> {
    if matches!(format, Format::Json) {
        return write(&serde_json::to_string_pretty(result).map_err(|_| "cannot write JSON")?);
    }
    const LABELS: [&str; 3] = ["accepted", "rejected", "ignored"];
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let show = |found: [[usize; 2]; 3], new: usize, seconds: u64, tokens: u64| {
        let counts = LABELS.iter().zip(found);
        let counts: Vec<_> = counts
            .filter(|(_, [_, all])| *all > 0)
            .map(|(label, [again, all])| format!("{label} {again} of {all}"))
            .collect();
        let found = match counts.is_empty() {
            true => "none".into(),
            false => counts.join(", "),
        };
        format!("found again: {found}. New: {new}. {seconds} s, {tokens} tokens")
    };
    let mut out = String::new();
    let (mut all, mut new, mut seconds, mut tokens, mut failed) = ([[0; 2]; 3], 0, 0, 0, 0);
    for case in list(&result["cases"]) {
        let name = |key: &str| case[key].as_str().unwrap_or_default().to_owned();
        let sha: String = name("sha").chars().take(7).collect();
        let _ = write!(out, "{}#{} {sha}: ", name("repo"), case["number"]);
        if case["error"].is_string() || case["failed_chunks"].as_u64() > Some(0) {
            failed += 1;
            let reason = match name("error") {
                reason if reason.is_empty() => case["errors"].to_string(),
                reason => reason,
            };
            let _ = writeln!(out, "not counted, as the review failed: {reason}");
            continue;
        }
        let mut found = [[0; 2]; 3];
        let mut details = String::new();
        for finding in list(&case["findings"]) {
            let Some(label) = LABELS.iter().position(|label| finding["label"] == *label) else {
                continue;
            };
            let again = finding["found"] == true;
            for counts in [&mut found, &mut all] {
                counts[label][0] += usize::from(again);
                counts[label][1] += 1;
            }
            // Only what went wrong.
            let text = match (LABELS[label], again) {
                ("accepted", false) => "missed",
                ("rejected", true) => "repeated",
                _ => continue,
            };
            let word = |key: &str| finding[key].as_str().unwrap_or_default().to_owned();
            let (path, line, title) = (word("path"), &finding["line"], word("title"));
            let _ = write!(details, "  {text}: {path}:{line} {title}");
            if finding["dropped"].is_string() {
                let _ = write!(details, " (dropped: {})", word("dropped"));
            }
            details.push('\n');
        }
        let extra = list(&case["new"]).len();
        let took = case["seconds"].as_u64().unwrap_or_default();
        let used = case["tokens"].as_u64().unwrap_or_default();
        (new, seconds, tokens) = (new + extra, seconds + took, tokens + used);
        let _ = writeln!(out, "{}\n{details}", show(found, extra, took, used));
    }
    let model = result["model"].as_str().unwrap_or_default();
    let _ = write!(
        out,
        "\nTotal for {model}, {}",
        show(all, new, seconds, tokens)
    );
    if failed > 0 {
        let _ = write!(out, ". Reviews that failed: {failed}");
    }
    out.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    write(&out)
}

fn text(result: &Value) -> String {
    let word = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut out = String::new();
    let threads = result["thread_resolution"]["threads"].as_array();
    if let Some(threads) = threads.filter(|threads| !threads.is_empty()) {
        out += "Thread resolution:\n";
        for thread in threads {
            let action = if thread["fixed"] == true {
                "RESOLVE"
            } else {
                "KEEP"
            };
            let (path, title) = (word(&thread["path"]), word(&thread["title"]));
            let _ = writeln!(out, "  [{action}] {path}:{} — {title}", thread["line"]);
        }
        let resolution = &result["thread_resolution"];
        let _ = writeln!(
            out,
            "  {} of {} fixed, {} resolved on GitHub.\n",
            resolution["fixed"],
            threads.len(),
            resolution["resolved"]
        );
    }
    if let Some(comment) = result["walkthrough_comment"].as_str() {
        let _ = writeln!(out, "{comment}\n\n---\n");
    }
    let summary = word(&result["summary"]);
    if !summary.is_empty() {
        let _ = writeln!(out, "{summary}\n");
    }
    let incomplete = result["status"] == "incomplete";
    let comments = result["comments"].as_array().map_or(&[][..], Vec::as_slice);
    for (n, comment) in comments.iter().enumerate() {
        let severity = word(&comment["severity"]).to_uppercase();
        let (path, title) = (word(&comment["path"]), word(&comment["title"]));
        let _ = writeln!(
            out,
            "{}. [{severity}] {path}:{} — {title}\n   {}",
            n + 1,
            comment["line"],
            word(&comment["body"])
        );
        if let Some(suggestion) = comment["suggestion"].as_str().filter(|s| !s.is_empty()) {
            let _ = writeln!(out, "   Suggestion: {suggestion}");
        }
        out.push('\n');
    }
    if incomplete {
        out += "Review incomplete: one or more review chunks failed.\n";
    } else if comments.is_empty() {
        out += "No issues found.\n";
    }
    if !comments.is_empty() {
        let (files, count) = (&result["reviewed_files"], comments.len());
        let _ = writeln!(out, "Reviewed {files} files, {count} comments.");
        if let Some(tokens) = result["token_usage"]["total_tokens"].as_u64() {
            let _ = writeln!(out, "Tokens used: {tokens}");
        }
    }
    // The text quotes code and a model, which must not control the terminal.
    out.retain(|c| !c.is_control() || matches!(c, '\n' | '\t'));
    out.trim_end().into()
}
