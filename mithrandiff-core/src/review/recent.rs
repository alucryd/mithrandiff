//! Tells the model what is new since the last review of a pull request, so that it
//! spends its time there. It still sees the whole diff.
use super::diff::{File, parse};
use std::collections::BTreeSet;

/// What changed since a complete review.
#[derive(Clone)]
pub struct Since {
    /// From that commit to this one.
    pub diff: String,
    /// Files that were reviewed, as limits can leave some out.
    pub reviewed: BTreeSet<String>,
}

/// First and last line, numbered after the change.
pub(super) type Lines = (u64, u64);

pub(super) const INTRO: &str = "You already reviewed this pull request. Below is its whole diff again, and each file that you know says what is new since then. Read the new lines closely, and use your tools for them and for what they can break elsewhere, also in lines and files that did not change. Do not investigate the known lines again. Only report a problem there if the new lines cause or reveal it, or if you are sure of a real defect. Files without such a note are new to you.";

/// Where a file changed. Lines that are gone count as the line after them.
fn places(file: &File) -> Vec<Lines> {
    changes(file, 0)
}

/// The same, but where lines are only gone, the last line is the one before the first.
pub(super) fn touched(file: &File) -> Vec<Lines> {
    changes(file, 1)
}

fn changes(file: &File, gap: u64) -> Vec<Lines> {
    let mut found: Vec<Lines> = vec![];
    for hunk in &file.hunks {
        let mut number = hunk.start;
        for line in hunk.text.lines().skip(1) {
            // Merged hunks keep their headers.
            if let Some(header) = line.strip_prefix("@@ ") {
                let start = header.split_once('+').map(|(_, rest)| rest);
                let start = start.and_then(|s| s.split([',', ' ']).next()?.parse().ok());
                number = start.unwrap_or(number);
                continue;
            }
            let sign = line.as_bytes().first();
            if matches!(sign, Some(b'+' | b'-')) {
                let to = match sign {
                    Some(b'-') => number.saturating_sub(gap),
                    _ => number,
                };
                match found.last_mut() {
                    Some((_, last)) if number <= *last + 1 => *last = to.max(*last),
                    _ => found.push((number, to)),
                }
            }
            if !matches!(sign, Some(b'-' | b'\\')) {
                number += 1;
            }
        }
    }
    found
}

pub(super) fn mark(files: &mut [File], since: &Since) {
    // Without notes, the review is a full one.
    let Ok(newer) = parse(&since.diff) else {
        return;
    };
    for file in files {
        if since.reviewed.contains(&file.path) {
            let same = newer.iter().filter(|f| f.path == file.path);
            file.recent = Some(same.flat_map(places).collect());
        }
    }
}

/// What the prompt says about a file, or nothing.
pub(super) fn describe(file: &File) -> Option<String> {
    // A merge also brings changes that are not part of the pull request.
    let shown = |&&(first, last): &&Lines| {
        let mut hunks = file.hunks.iter();
        hunks.any(|h| first <= h.start + h.length && h.start <= last)
    };
    let lines: Vec<_> = file
        .recent
        .as_ref()?
        .iter()
        .filter(shown)
        .map(|(first, last)| match first == last {
            true => first.to_string(),
            false => format!("{first}-{last}"),
        })
        .collect();
    Some(if lines.is_empty() {
        "Nothing here is new since your last review.\n".into()
    } else {
        format!(
            "New since your last review: changes at new lines {}.\n",
            lines.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::{Config, Pass, Plan, Severity, findings::minimum};

    #[test]
    fn only_names_new_places_in_the_diff() {
        let patch = |path: &str, hunks: &str| format!("--- a/{path}\n+++ b/{path}\n{hunks}");
        let whole = [
            patch(
                "a.rs",
                "@@ -1,2 +1,4 @@\n x\n+one\n+two\n y\n@@ -30 +32 @@\n-b\n+c\n",
            ),
            patch("b.rs", "@@ -1 +1 @@\n-x\n+y\n"),
            patch("late.rs", "@@ -1 +1 @@\n-x\n+y\n"),
        ];
        let mut files = parse(&whole.concat()).unwrap();
        let newer = "@@ -1,3 +1,3 @@\n x\n-old\n one\n+two\n@@ -30,2 +32 @@\n-gone\n c\n@@ -90 +91 @@\n-merged\n+in\n";
        let since = Since {
            diff: patch("a.rs", newer),
            reviewed: ["a.rs", "b.rs"].map(String::from).into(),
        };
        mark(&mut files, &since);
        let said: Vec<_> = files.iter().map(describe).collect();
        assert_eq!(
            said[0].as_deref(),
            Some("New since your last review: changes at new lines 2-3, 32.\n")
        );
        assert!(said[1].as_ref().unwrap().starts_with("Nothing here"));
        assert_eq!(said[2], None);
    }

    /// The code context needs the exact lines, also after hunks were joined.
    #[test]
    fn joined_hunks_keep_their_line_numbers() {
        let diff = "--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@ fn a+9\n x\n-b\n+c\n@@ -9,2 +9,3 @@ fn b\n x\n+d\n y\n";
        let mut files = parse(diff).unwrap();
        files[0].merge_nearby(10);
        assert_eq!(files[0].hunks.len(), 1);
        assert_eq!(places(&files[0]), [(2, 2), (10, 10)]);
        assert_eq!(touched(&files[0]), [(2, 2), (10, 10)]);
        let gone = parse("--- a/a.rs\n+++ b/a.rs\n@@ -3,3 +3,2 @@\n x\n-b\n y\n").unwrap();
        assert_eq!(
            (places(&gone[0]), touched(&gone[0])),
            (vec![(4, 4)], vec![(4, 3)])
        );
    }

    /// Its findings are all suggestions, which would be thrown away.
    #[test]
    fn follow_ups_do_not_look_for_simpler_code() {
        let has_quality = |round| {
            let mut config = Config {
                round,
                ..Config::default()
            };
            config.review.quality_pass = true;
            assert_eq!(minimum(&config) == Severity::Warning, round > 1);
            let diff = "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\n";
            let plan = Plan::prepare(diff, config, |s| s.len() / 4).unwrap();
            plan.passes().iter().any(|(pass, _)| *pass == Pass::Quality)
        };
        assert!(has_quality(1));
        assert!(!has_quality(2));
    }
}
