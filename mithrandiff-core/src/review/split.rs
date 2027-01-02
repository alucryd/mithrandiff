//! Splits a file that is too large for one request, so that all of it is reviewed.
use super::diff::{File, Hunk};

/// Room for the header of a hunk.
const HEADER: usize = 20;

fn tokens(text: &str) -> usize {
    text.chars().count() / 4
}

/// The first old and new line of a hunk header.
pub(super) fn starts(header: &str) -> Option<(u64, u64)> {
    let (old, new) = header.strip_prefix("@@ -")?.split_once(" +")?;
    let first = |s: &str| s.split([',', ' ']).next()?.parse().ok();
    Some((first(old)?, first(new)?))
}

/// Lines of a hunk with a header of their own.
#[derive(Default)]
struct Piece {
    old: (u64, u64),
    new: (u64, u64),
    size: usize,
    text: String,
}

impl Piece {
    fn at(old: u64, new: u64) -> Self {
        Self {
            old: (old, 0),
            new: (new, 0),
            ..Self::default()
        }
    }

    fn finish(self, hunks: &mut Vec<Hunk>) {
        if self.text.is_empty() {
            return;
        }
        let ((old, left), (new, right)) = (self.old, self.new);
        // A range without lines counts from the line before it.
        let before = |start: u64, count| {
            if count == 0 {
                start - u64::from(start > 0)
            } else {
                start
            }
        };
        let (old, new) = (before(old, left), before(new, right));
        hunks.push(Hunk {
            start: new,
            length: right,
            text: format!("@@ -{old},{left} +{new},{right} @@\n{}", self.text),
        });
    }
}

/// The hunk in pieces that fit, cut between lines. One line can still be too long.
fn cut(hunk: &Hunk, room: usize, hunks: &mut Vec<Hunk>) {
    let mut piece = Piece::default();
    for line in hunk.text.split_inclusive('\n') {
        // Nearby hunks are merged, so there can be more than one header.
        if let Some((old, new)) = starts(line) {
            std::mem::replace(&mut piece, Piece::at(old, new)).finish(hunks);
            continue;
        }
        let marker = line.starts_with('\\');
        let size = line.chars().count();
        if !marker && !piece.text.is_empty() && (piece.size + size) / 4 > room {
            let next = Piece::at(piece.old.0 + piece.old.1, piece.new.0 + piece.new.1);
            std::mem::replace(&mut piece, next).finish(hunks);
        }
        piece.old.1 += u64::from(!marker && !line.starts_with('+'));
        piece.new.1 += u64::from(!marker && !line.starts_with('-'));
        piece.size += size;
        piece.text += line;
    }
    piece.finish(hunks);
}

/// Parts of this file that each fit `room` tokens.
pub(super) fn split(file: &File, room: usize) -> Vec<File> {
    let room = room.saturating_sub(HEADER).max(1);
    let mut hunks = vec![];
    for hunk in &file.hunks {
        if tokens(&hunk.text) <= room {
            hunks.push(hunk.clone());
        } else {
            cut(hunk, room, &mut hunks);
        }
    }
    let mut parts: Vec<Vec<Hunk>> = vec![];
    let mut left = 0;
    for hunk in hunks {
        let size = tokens(&hunk.text);
        match parts.last_mut() {
            Some(part) if size <= left => {
                part.push(hunk);
                left -= size;
            }
            _ => {
                parts.push(vec![hunk]);
                left = room.saturating_sub(size);
            }
        }
    }
    let count = parts.len();
    let parts = parts.into_iter().enumerate().map(|(index, hunks)| {
        let mut part = file.clone();
        part.hunks = hunks;
        part.part = (index + 1, count);
        super::moved::narrow(&mut part);
        part
    });
    parts.collect()
}

#[cfg(test)]
mod tests {
    use super::super::diff::parse;
    use super::*;

    #[test]
    fn keeps_every_line_and_its_number() {
        let new: String = (1..=30).map(|n| format!("+line {n:02}\n")).collect();
        let text = format!(
            "--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,32 @@\n one\n-two\n{new} three\n\\ No newline at end of file\n"
        );
        let file = parse(&text).unwrap().remove(0);
        let parts = split(&file, 40);
        assert!(parts.len() > 2);
        let hunks: Vec<_> = parts.iter().flat_map(|p| &p.hunks).collect();
        // The header and its lines agree, so that they parse again.
        let again: String = hunks.iter().map(|h| h.text.as_str()).collect();
        let again = parse(&format!("--- a/a.rs\n+++ b/a.rs\n{again}")).unwrap();
        assert_eq!((again[0].added, again[0].removed), (30, 1));
        let mut next = 1;
        for hunk in &hunks {
            assert_eq!(hunk.start, next);
            next += hunk.length;
        }
        assert_eq!(next, 33);
        assert!(
            parts
                .iter()
                .all(|p| p.hunks.iter().map(|h| tokens(&h.text)).sum::<usize>() <= 40)
        );
        assert_eq!(parts[1].part, (2, parts.len()));
    }
}
