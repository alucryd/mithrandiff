//! Finds code that a patch only moved, so that the model does not review it as new.
use super::{diff::File, split::starts};
use std::collections::HashMap;

/// Lines with letters or digits that a block needs. Fewer can match by chance.
const SMALLEST: usize = 5;
/// A line that was removed more often than this does not start a block.
const COMMON: usize = 50;
/// Blocks listed per file.
const LISTED: usize = 40;

/// First and last line.
type Lines = (u64, u64);

#[derive(Clone)]
pub(super) struct Move {
    /// Whether the lines came to this file, or left it.
    came: bool,
    /// Numbered after the change if they came, before it if they left.
    here: Lines,
    there: Lines,
    other: String,
}

struct Line<'a> {
    file: usize,
    number: u64,
    /// Without indentation, which a move often changes.
    text: &'a str,
}

fn significant(text: &str) -> bool {
    text.contains(|c: char| c.is_alphanumeric())
}

/// The removed and the added lines of a file.
fn changed(index: usize, file: &File) -> (Vec<Line<'_>>, Vec<Line<'_>>) {
    let (mut removed, mut added) = (vec![], vec![]);
    for hunk in &file.hunks {
        let (mut old, mut new) = (0, 0);
        for line in hunk.text.lines() {
            // Nearby hunks are merged, so there can be more than one header.
            if let Some(header) = starts(line) {
                (old, new) = header;
                continue;
            }
            let entry = |number| Line {
                file: index,
                number,
                text: line[1..].trim(),
            };
            match line.as_bytes().first() {
                Some(b'-') => {
                    removed.push(entry(old));
                    old += 1;
                }
                Some(b'+') => {
                    added.push(entry(new));
                    new += 1;
                }
                Some(b'\\') => {}
                _ => {
                    old += 1;
                    new += 1;
                }
            }
        }
    }
    (removed, added)
}

/// How many lines are the same from here on, without a gap on either side.
fn shared(removed: &[Line], added: &[Line], used: &[bool]) -> usize {
    let follows = |lines: &[Line], n: usize| {
        lines[n].file == lines[0].file && lines[n].number == lines[0].number + n as u64
    };
    (0..removed.len().min(added.len()))
        .take_while(|&n| {
            !used[n] && removed[n].text == added[n].text && follows(removed, n) && follows(added, n)
        })
        .count()
}

/// Call it with the whole patch, as code can come from a file nobody reviews.
pub(super) fn mark(files: &mut [File]) {
    let (mut removed, mut added) = (vec![], vec![]);
    for (index, file) in files.iter().enumerate() {
        let (old, new) = changed(index, file);
        removed.extend(old);
        added.extend(new);
    }
    let mut places: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, line) in removed.iter().enumerate() {
        if significant(line.text) {
            places.entry(line.text).or_default().push(i);
        }
    }
    let mut used = vec![false; removed.len()];
    let mut moves = vec![];
    let mut at = 0;
    while at < added.len() {
        let found = places.get(added[at].text).filter(|p| p.len() <= COMMON);
        let best = found
            .into_iter()
            .flatten()
            .map(|&from| (shared(&removed[from..], &added[at..], &used[from..]), from))
            // The first of equal length.
            .max_by_key(|&(length, from)| (length, std::cmp::Reverse(from)));
        let Some((length, from)) = best.filter(|&(length, _)| {
            let block = &added[at..at + length];
            block.iter().filter(|line| significant(line.text)).count() >= SMALLEST
        }) else {
            at += 1;
            continue;
        };
        used[from..from + length].fill(true);
        let range = |line: &Line| (line.number, line.number + length as u64 - 1);
        let (old, new) = (&removed[from], &added[at]);
        moves.push((old.file, range(old), new.file, range(new)));
        at += length;
    }
    for (source, before, target, after) in moves {
        let (from, to) = (files[source].path.clone(), files[target].path.clone());
        files[target].moved.push(Move {
            came: true,
            here: after,
            there: before,
            other: files[source].old.clone().unwrap_or(from),
        });
        files[source].moved.push(Move {
            came: false,
            here: before,
            there: after,
            other: to,
        });
    }
}

/// Forget the lines that are in another part of the file.
pub(super) fn narrow(part: &mut File) {
    let mut moves = std::mem::take(&mut part.moved);
    let (removed, added) = changed(0, part);
    moves.retain(|m| {
        let lines = if m.came { &added } else { &removed };
        let (first, last) = m.here;
        lines.iter().any(|l| (first..=last).contains(&l.number))
    });
    part.moved = moves;
}

/// What the prompt says about a file, or nothing.
pub(super) fn describe(moves: &[Move]) -> String {
    if moves.is_empty() {
        return String::new();
    }
    let mut text = String::from(
        "Moved code. These lines only changed their place or indentation, so do not review them as new code. Look at the lines around them, and at what the move itself can break.\n",
    );
    for m in moves.iter().take(LISTED) {
        let ((a, b), (c, d)) = (m.here, m.there);
        text += &if m.came {
            format!("- New lines {a}-{b} were lines {c}-{d} of `{}`\n", m.other)
        } else {
            format!(
                "- Old lines {a}-{b} are now lines {c}-{d} of `{}`\n",
                m.other
            )
        };
    }
    if moves.len() > LISTED {
        text += &format!("- and {} more\n", moves.len() - LISTED);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::super::{Config, Plan, diff::parse};
    use super::*;

    fn block(sign: char, indent: &str, names: std::ops::Range<usize>) -> String {
        names
            .map(|n| format!("{sign}{indent}call_{n}();\n"))
            .collect()
    }

    #[test]
    fn finds_blocks_across_files_and_indentation() {
        let old = format!(
            "--- a/old.rs\n+++ b/old.rs\n@@ -10,9 +10,1 @@\n context\n{}",
            block('-', "    ", 0..8)
        );
        let new = format!(
            "--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1,9 @@\n+mod a;\n{}{}",
            block('+', "", 0..6),
            "+changed();\n+call_7();\n"
        );
        let mut files = parse(&format!("{old}{new}")).unwrap();
        mark(&mut files);
        let texts: Vec<_> = files.iter().map(|f| describe(&f.moved)).collect();
        assert!(texts[0].ends_with("- Old lines 11-16 are now lines 2-7 of `new.rs`\n"));
        assert!(texts[1].ends_with("- New lines 2-7 were lines 11-16 of `old.rs`\n"));
    }

    #[test]
    fn merged_hunks_keep_their_line_numbers() {
        let diff = "--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,2 @@\n x\n-b\n+c\n@@ -9,2 +12,2 @@ fn b\n x\n-d\n+e\n";
        let mut files = parse(diff).unwrap();
        files[0].merge_nearby(20);
        assert_eq!(files[0].hunks.len(), 1);
        let (removed, added) = changed(0, &files[0]);
        let numbers = |lines: Vec<Line>| lines.iter().map(|l| l.number).collect::<Vec<_>>();
        assert_eq!(
            (numbers(removed), numbers(added)),
            (vec![2, 10], vec![2, 13])
        );
    }

    #[test]
    fn tells_the_model_even_if_the_source_is_left_out() {
        let patch = format!(
            "--- a/old.rs\n+++ /dev/null\n@@ -1,6 +0,0 @@\n{}--- /dev/null\n+++ b/new.rs\n@@ -0,0 +1,6 @@\n{}",
            block('-', "", 0..6),
            block('+', "", 0..6)
        );
        let plan = Plan::prepare(&patch, Config::default(), |s| s.len() / 4).unwrap();
        let messages = plan.requests().next().unwrap().unwrap();
        let text = &messages.last().unwrap().content;
        assert!(text.contains("- New lines 1-6 were lines 1-6 of `old.rs`"));
        assert!(!text.contains("Old lines"));
    }

    #[test]
    fn ignores_small_blocks_and_copies() {
        // Four lines are too few, and the second copy is new code.
        for (removed, added, expected) in [(0..4, 1, 0), (0..6, 2, 1)] {
            let (lines, copies) = (removed.len(), removed.len() * added);
            let text = format!(
                "--- a/a.rs\n+++ b/a.rs\n@@ -1,{lines} +0,0 @@\n{}--- /dev/null\n+++ b/b.rs\n@@ -0,0 +1,{copies} @@\n{}",
                block('-', "", removed.clone()),
                block('+', "", removed).repeat(added)
            );
            let mut files = parse(&text).unwrap();
            mark(&mut files);
            assert_eq!(files[1].moved.len(), expected);
        }
    }
}
