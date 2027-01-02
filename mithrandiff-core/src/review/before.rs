//! Files as they were before the pull request, by undoing its diff. The base
//! branch itself may have moved on since.
use super::diff::{Change, File};

pub struct Originals(pub(super) Vec<File>);

impl Originals {
    fn file(&self, path: &str) -> Option<&File> {
        let old = |file: &&File| file.old.as_deref() == Some(path);
        let new = |file: &&File| file.path == path;
        self.0.iter().find(old).or_else(|| self.0.iter().find(new))
    }

    /// Where a file that changed is now. The path may be the one before.
    pub fn current(&self, path: &str) -> Option<&str> {
        self.file(path).map(|file| file.path.as_str())
    }

    /// The earlier content, given what is there now. Fails with a text for the model.
    pub fn content(&self, path: &str, now: Option<&str>) -> Result<String, String> {
        let failed = || format!("[failed to read `{path}` as it was]");
        let file = self.file(path).ok_or_else(failed)?;
        if file.change == Change::Added {
            return Err(format!("[the pull request adds `{path}`]"));
        }
        let now = match now {
            None if file.change == Change::Deleted => "",
            now => now.ok_or_else(failed)?,
        };
        undo(file, now).ok_or_else(failed)
    }
}

/// None if the diff does not belong to this content.
pub(super) fn undo(file: &File, now: &str) -> Option<String> {
    let mut rest = now.split_inclusive('\n');
    let mut at = 0;
    let mut before = String::new();
    for hunk in &file.hunks {
        // A hunk that leaves no lines names the one before it.
        let first = hunk.start.checked_sub(u64::from(hunk.length > 0))?;
        while at < first {
            before += rest.next()?;
            at += 1;
        }
        let mut lines = hunk.text.split_inclusive('\n').skip(1).peekable();
        while let Some(line) = lines.next() {
            let (kind, mut text) = match line.strip_prefix(['+', '-', ' ']) {
                Some(text) => (line.as_bytes()[0], text),
                // Some tools drop the space of an empty line.
                None => (b' ', line),
            };
            if lines.next_if(|next| next.starts_with('\\')).is_some() {
                text = text.strip_suffix('\n').unwrap_or(text);
            }
            if kind != b'-' {
                if rest.next()? != text {
                    return None;
                }
                at += 1;
            }
            if kind != b'+' {
                before += text;
            }
        }
    }
    before.extend(rest);
    Some(before)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::review::diff::parse;
    use std::{fs, process::Command};

    /// What Git says changed between the two.
    fn diff(before: &str, now: &str, context: usize) -> String {
        let id = format!("{}-{:?}", std::process::id(), std::thread::current().id());
        let folder = std::env::temp_dir().join(format!("mithrandiff-before-{id}"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("old"), before).unwrap();
        fs::write(folder.join("new"), now).unwrap();
        let git = Command::new("git")
            .args(["diff", "--no-index", "--no-color", "--no-ext-diff"])
            .args([&format!("-U{context}"), "old", "new"])
            .current_dir(&folder)
            .output()
            .unwrap();
        fs::remove_dir_all(&folder).unwrap();
        String::from_utf8(git.stdout).unwrap()
    }

    #[test]
    fn undoes_what_git_shows() {
        let many = |skip: usize| -> String {
            let lines = (0..60).filter(|n| n % skip != 0);
            lines.map(|n| format!("line {n}\n")).collect()
        };
        let texts = [
            String::new(),
            "a\n".into(),
            "a".into(),
            "a\n\nb\r\n+c\n-d".into(),
            "\n\nb\r\n-d\n\\ e\n".into(),
            many(7),
            many(11),
            many(60),
        ];
        for before in &texts {
            for now in texts.iter().filter(|now| *now != before) {
                for context in [0, 3] {
                    let files = parse(&diff(before, now, context)).unwrap();
                    let undone = undo(&files[0], now);
                    assert_eq!(undone.as_ref(), Some(before), "{now:?} {context}");
                }
            }
        }
        let files = parse(&diff(&texts[5], &texts[6], 3)).unwrap();
        assert_eq!(undo(&files[0], "something else\n"), None);
    }

    #[test]
    fn follows_renamed_added_and_deleted_files() {
        let patch = "diff --git a/old.rs b/new.rs\nsimilarity index 100%\nrename from old.rs\nrename to new.rs\n\
            diff --git a/gone.rs b/gone.rs\ndeleted file mode 100644\n--- a/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\n\
            diff --git a/added.rs b/added.rs\nnew file mode 100644\n--- /dev/null\n+++ b/added.rs\n@@ -0,0 +1 @@\n+added\n";
        let files = Originals(parse(patch).unwrap());
        assert_eq!(files.current("old.rs"), Some("new.rs"));
        assert_eq!(files.current("other.rs"), None);
        for path in ["old.rs", "new.rs"] {
            assert_eq!(files.content(path, Some("same\n")), Ok("same\n".into()));
        }
        assert_eq!(files.content("gone.rs", None), Ok("gone\n".into()));
        assert!(files.content("new.rs", None).is_err());
        let added = files.content("added.rs", Some("added\n"));
        assert_eq!(added, Err("[the pull request adds `added.rs`]".into()));
    }
}
