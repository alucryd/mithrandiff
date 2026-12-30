//! What a branch of the local checkout changes. Only committed content is read.
use crate::fetch::KEPT;
use mithrandiff_core::index::{CONVENTIONS, conventions};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    process::{Command, Stdio},
};

/// Larger files are not read, as in Python.
const LARGEST: u64 = 1024 * 1024;

#[derive(Default)]
pub(crate) struct Branch {
    /// Since it left the base.
    pub diff: String,
    pub conventions: String,
    /// The Git object of every readable file.
    pub files: BTreeMap<String, String>,
}

impl Branch {
    pub async fn read(&self, path: &str) -> Option<String> {
        let blob = self.files.get(path)?.clone();
        let read = tokio::task::spawn_blocking(move || text(&blob));
        read.await.ok()?.ok()?
    }

    /// These files, with None for one that is not text.
    pub async fn read_all(
        &self,
        paths: impl Iterator<Item = &String>,
    ) -> crate::Result<BTreeMap<String, Option<String>>> {
        let wanted: Vec<_> = paths
            .filter_map(|path| Some((path.clone(), self.files.get(path)?.clone())))
            .collect();
        tokio::task::spawn_blocking(move || batch(wanted, KEPT))
            .await
            .ok()
            .flatten()
            .ok_or("could not read the files of the branch")
    }
}

/// Contents by path, from the ID of each. None if they have more than `limit` bytes.
fn batch(wanted: Vec<(String, String)>, limit: usize) -> Option<BTreeMap<String, Option<String>>> {
    let mut git = Command::new("git")
        .args(["--no-replace-objects", "cat-file", "--batch"])
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let mut input = git.stdin.take()?;
    let ids: String = wanted.iter().map(|(_, id)| format!("{id}\n")).collect();
    // Git answers while it still reads, so both at once.
    let writer = std::thread::spawn(move || input.write_all(ids.as_bytes()));
    let mut output = BufReader::new(git.stdout.take()?);
    let read = || {
        let mut found = BTreeMap::new();
        let mut left = limit;
        for (path, _) in wanted {
            // "<ID> blob <size>", the content and a line break.
            let mut head = String::new();
            output.read_line(&mut head).ok()?;
            let size: usize = head.trim_end().rsplit_once(' ')?.1.parse().ok()?;
            left = left.checked_sub(size)?;
            let mut content = vec![0; size + 1];
            output.read_exact(&mut content).ok()?;
            content.pop();
            found.insert(path, decoded(&content));
        }
        Some(found)
    };
    let found = read();
    drop(output);
    let _ = writer.join();
    let done = git.wait().is_ok_and(|status| status.success());
    found.filter(|_| done)
}

fn decoded(content: &[u8]) -> Option<String> {
    (!content.contains(&0)).then(|| String::from_utf8_lossy(content).into_owned())
}

fn git(args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("--no-replace-objects")
        .args(args)
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .map_err(|_| "Git is required to review a branch")?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    Err(format!("could not read the branch: {}", detail.trim()))
}

/// None if it is not text.
fn text(blob: &str) -> Result<Option<String>, String> {
    Ok(decoded(&git(&["cat-file", "blob", blob])?))
}

fn id(args: &[&str]) -> Result<String, String> {
    let id = String::from_utf8_lossy(&git(args)?).trim().to_owned();
    if id.is_empty() {
        return Err("could not read the branch: no result".into());
    }
    Ok(id)
}

/// The commits are resolved once, so a commit made meanwhile changes nothing.
pub(crate) fn branch(base: &str) -> Result<Branch, String> {
    let head = id(&["rev-parse", "--verify", "HEAD^{commit}"])?;
    let base = format!("{base}^{{commit}}");
    let base = id(&["rev-parse", "--verify", "--end-of-options", &base])?;
    let base = id(&["merge-base", &base, &head])?;
    // The user's Git settings must not change the format or run other programs.
    let diff = git(&[
        "-c",
        "core.quotePath=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--submodule=short",
        &base,
        &head,
        "--",
    ])?;

    let tree = git(&["ls-tree", "--full-tree", "-rlz", &head])?;
    let tree = String::from_utf8_lossy(&tree);
    let mut files = BTreeMap::new();
    for entry in tree.split_terminator('\0') {
        let Some((metadata, path)) = entry.split_once('\t') else {
            continue;
        };
        let fields: Vec<_> = metadata.split_whitespace().collect();
        // Not a symbolic link or submodule.
        let ["100644" | "100755", _, blob, size] = fields[..] else {
            continue;
        };
        if size.parse().is_ok_and(|size: u64| size <= LARGEST) {
            files.insert(path.to_owned(), blob.to_owned());
        }
    }
    let mut rules = BTreeMap::new();
    for path in CONVENTIONS {
        if let Some(blob) = files.get(path)
            && let Some(content) = text(blob)?
        {
            rules.insert(path.to_owned(), content);
        }
    }
    Ok(Branch {
        diff: String::from_utf8_lossy(&diff).into_owned(),
        conventions: conventions(&rules),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_no_more_than_the_limit() {
        let blob = id(&["rev-parse", "HEAD:Cargo.toml"]).unwrap();
        let content = text(&blob).unwrap();
        let size = content.as_ref().unwrap().len();
        // More than a pipe holds, so Git still writes when reading stops.
        let wanted: Vec<_> = (0..1000).map(|i| (i.to_string(), blob.clone())).collect();
        let all = batch(wanted.clone(), size * 1000).unwrap();
        assert!(all.len() == 1000 && all.values().all(|found| *found == content));
        assert!(batch(wanted, size * 1000 - 1).is_none());
    }
}
