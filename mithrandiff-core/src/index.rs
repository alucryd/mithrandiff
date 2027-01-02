//! What the code index holds, and how a model fills it. The caller fetches the
//! files, asks the model and stores the results.
use crate::review::{DATA, Message, REVIEW, globs, language};
use globset::GlobSet;
use minijinja::context;
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

/// Files per request. Larger batches made a whole run wait for one reply.
const BATCH: usize = 3;
/// Files of this many characters get a request of their own.
const LARGE: usize = 5000;
/// Files below this many characters have nothing to describe. Python has 600,
/// which leaves out most migrations, for example.
const TRIVIAL: usize = 100;
const FOLDERS: usize = 15;

/// Decides which files belong in the index.
pub struct Scope {
    skip: GlobSet,
    exclude: GlobSet,
}

impl Scope {
    /// `exclude` is `filter.exclude_patterns`, as for reviews.
    pub fn new(exclude: &[String]) -> Result<Self, &'static str> {
        Ok(Self {
            skip: globs(&DATA.index_skip)?,
            exclude: globs(exclude)?,
        })
    }

    /// Whether `exclude` names this file.
    pub fn excludes(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        self.exclude.is_match(path) || self.exclude.is_match(name)
    }

    pub fn contains(&self, path: &str) -> bool {
        let name = path.rsplit('/').next().unwrap_or(path);
        let language = language(name);
        !language.is_empty()
            && !DATA.unindexed.iter().any(|l| l == language)
            && !(self.skip.is_match(path) || self.skip.is_match(name))
            && !self.excludes(path)
    }
}

#[derive(Clone, Debug)]
pub struct Source {
    pub path: String,
    pub content: String,
}

impl Source {
    /// Stored without a summary, so that it can still be found.
    pub fn is_trivial(&self) -> bool {
        self.content.chars().count() < TRIVIAL
    }

    pub fn lines(&self) -> usize {
        self.content.lines().count()
    }

    pub fn without_summary(&self) -> Summary {
        Summary {
            path: self.path.clone(),
            language: language(&self.path).into(),
            ..Summary::default()
        }
    }
}

/// Group files into requests. Large ones do not hold up the others.
pub fn batches(files: Vec<Source>) -> Vec<Vec<Source>> {
    let (large, small): (Vec<_>, Vec<_>) = files
        .into_iter()
        .partition(|f| f.content.chars().count() >= LARGE);
    let mut batches: Vec<_> = large.into_iter().map(|f| vec![f]).collect();
    batches.extend(small.chunks(BATCH).map(<[_]>::to_vec));
    batches
}

fn request(system: String, user: &str) -> Vec<Message> {
    let message = |role, content| Message { role, content };
    vec![message("system", system), message("user", user.into())]
}

pub fn summarize(files: &[Source]) -> Result<Vec<Message>, &'static str> {
    let files: Vec<_> = files
        .iter()
        .map(|f| context!(path=>f.path.as_str(), content=>f.content.as_str()))
        .collect();
    let system = REVIEW
        .get_template("summarize")
        .and_then(|template| template.render(context!(files)))
        .map_err(|_| "could not render the indexing prompt")?;
    Ok(request(system, "Summarize the files above."))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Symbol {
    pub name: String,
    pub kind: String,
    pub signature: String,
    pub description: String,
}

/// What the model says about a file, without duplicates.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    pub path: String,
    pub language: String,
    pub summary: String,
    pub symbols: Vec<Symbol>,
    pub imports: BTreeSet<String>,
    /// A symbol here, then the file and the symbol it uses.
    pub calls: BTreeSet<(String, String, String)>,
    /// Kind and target outside the repository, with a description.
    pub external: BTreeMap<(String, String), String>,
}

/// Make strings valid that contain line breaks or stray backslashes, as in
/// `App\Models`.
fn repaired(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => {
                let escaped = chars.next_if(|next| "\"\\/bfnrtu".contains(*next));
                out.push('\\');
                out.push(escaped.unwrap_or('\\'));
                continue;
            }
            c if quoted && c.is_ascii_control() => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
                continue;
            }
            _ => {}
        }
        out.push(c);
    }
    out
}

/// The first JSON value in a reply, whatever surrounds it.
fn json_in(reply: &str) -> Option<Value> {
    static THOUGHTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<think>.*?</think(?:ing)?>").unwrap());
    let reply = THOUGHTS.replace_all(reply, "");
    let text = &reply[reply.find(['{', '['])?..];
    let first = |text: &str| {
        let mut values = serde_json::Deserializer::from_str(text).into_iter::<Value>();
        values.next()?.ok()
    };
    first(text).or_else(|| first(&repaired(text)))
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_owned()
}

fn list<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten()
}

fn summary(data: &Value) -> Summary {
    let mut symbols: Vec<Symbol> = vec![];
    for item in list(data, "symbols") {
        let kind = text(item, "kind");
        let symbol = Symbol {
            name: text(item, "name"),
            kind: if kind.is_empty() {
                "function".into()
            } else {
                kind
            },
            signature: text(item, "signature"),
            description: text(item, "description"),
        };
        // Overloads share a name. The index keeps the last one.
        match symbols.iter_mut().find(|s| s.name == symbol.name) {
            _ if symbol.name.is_empty() => {}
            Some(same) => *same = symbol,
            None => symbols.push(symbol),
        }
    }
    let calls = list(data, "symbol_references").flat_map(|from| {
        list(from, "calls").map(|to| (text(from, "source"), text(to, "path"), text(to, "symbol")))
    });
    let mut external = BTreeMap::new();
    for item in list(data, "external_refs") {
        let key = (text(item, "kind"), text(item, "target"));
        if !key.0.is_empty() && !key.1.is_empty() {
            external
                .entry(key)
                .or_insert_with(|| text(item, "description"));
        }
    }
    Summary {
        path: text(data, "path"),
        language: text(data, "language"),
        summary: text(data, "summary"),
        symbols,
        imports: list(data, "imports")
            .filter_map(|i| i.as_str().map(Into::into))
            .collect(),
        calls: calls
            .filter(|(from, path, to)| ![from, path, to].iter().any(|s| s.is_empty()))
            .collect(),
        external,
    }
}

/// The summaries of these files in a reply. Python drops a file for one bad
/// entry. This only drops the entry. A single file is recognised by any path, as
/// models shorten it.
pub fn summaries(reply: &str, files: &[Source]) -> Vec<Summary> {
    let data = json_in(reply).unwrap_or_default();
    let found = data["files"].as_array().or(data.as_array());
    let found: BTreeMap<&str, &Value> = found
        .into_iter()
        .flatten()
        .filter_map(|file| Some((file["path"].as_str()?, file)))
        .collect();
    let sole = (files.len() == 1 && found.len() == 1)
        .then(|| found.values().next())
        .flatten();
    files
        .iter()
        .filter_map(|file| {
            let data = found.get(&*file.path).or(sole)?;
            Some(Summary {
                path: file.path.clone(),
                ..summary(data)
            })
        })
        // Stored, it would count as done until the file changes.
        .filter(|about| !about.summary.trim().is_empty())
        .collect()
}

/// The folder of a file. The root is empty.
pub fn folder(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Folder {
    pub path: String,
    pub files: usize,
    /// Its first files that have a summary.
    described: Vec<String>,
}

/// Folders to describe, in groups that fit a request. `files` holds the path
/// and summary of every indexed file, and `only` limits the folders.
pub fn folders(
    files: &BTreeMap<String, String>,
    only: Option<&BTreeSet<String>>,
) -> Vec<Vec<Folder>> {
    let mut found: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for (path, summary) in files {
        found.entry(folder(path)).or_default().push((path, summary));
    }
    let folders: Vec<_> = found
        .into_iter()
        .filter(|(path, _)| only.is_none_or(|only| only.contains(*path)))
        .map(|(path, files)| Folder {
            path: path.into(),
            files: files.len(),
            described: files
                .iter()
                .filter(|(_, summary)| !summary.is_empty())
                .take(30)
                .map(|(path, summary)| {
                    let name = path.rsplit('/').next().unwrap_or(path);
                    format!("- {name}: {summary}")
                })
                .collect(),
        })
        .filter(|folder| !folder.described.is_empty())
        .collect();
    folders.chunks(FOLDERS).map(<[_]>::to_vec).collect()
}

const ROOT: &str = "(root)";

pub fn describe(folders: &[Folder]) -> Vec<Message> {
    let sections: Vec<_> = folders
        .iter()
        .map(|folder| {
            let path = if folder.path.is_empty() {
                ROOT
            } else {
                &folder.path
            };
            let described = folder.described.join("\n");
            format!("### {path} ({} files)\n{described}", folder.files)
        })
        .collect();
    let system = format!(
        "You are a code indexing assistant. For each directory below, \
         generate a concise 1-2 sentence summary describing what it \
         contains and its purpose.\n\n{}\n\nRespond with JSON: \
         {{\"directories\": [{{\"path\": \"<dir>\", \"summary\": \"...\"}}, ...]}}. \
         Use \"(root)\" as the path for the repo-root directory.",
        sections.join("\n\n")
    );
    request(system, "Summarize these directories.")
}

/// Path and summary of these folders in a reply.
pub fn descriptions(reply: &str, folders: &[Folder]) -> BTreeMap<String, String> {
    let data = json_in(reply).unwrap_or_default();
    list(&data, "directories")
        .filter_map(|entry| {
            let path = match entry["path"].as_str()?.trim() {
                ROOT => "",
                path => path,
            };
            let summary = entry["summary"].as_str()?.trim();
            let known = folders.iter().any(|f| f.path == path);
            (known && !summary.is_empty()).then(|| (path.into(), summary.into()))
        })
        .collect()
}

/// Files that tell contributors how to write code, the most relevant first.
pub const CONVENTIONS: [&str; 7] = [
    "AGENTS.md",
    "CONTRIBUTING.md",
    "CONVENTIONS.md",
    "STYLE.md",
    "STYLEGUIDE.md",
    ".github/copilot-instructions.md",
    ".cursorrules",
];

/// Leave out sections about setup or how to contribute.
fn rules_in(text: &str) -> String {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(#{1,6})\s").unwrap());
    static OTHER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)^#{1,3}\s+(table of contents|toc|license|prerequisites|installation|getting started|setup|how to run|running|build|deploy|code of conduct|contributors|acknowledg(e?)ments|how to contribute|reporting (issues|bugs)|filing (issues|bugs)|pull requests?|opening (a )?pull request|getting help)\b",
        )
        .unwrap()
    });
    let mut kept = vec![];
    let mut skipping = None;
    for line in text.lines() {
        let level = HEADER.captures(line).map(|c| c[1].len());
        if let Some(level) = level
            && skipping.is_none_or(|skipped| level <= skipped)
        {
            skipping = OTHER.is_match(line).then_some(level);
        }
        if skipping.is_none() {
            kept.push(line);
        }
    }
    kept.join("\n").trim().to_owned()
}

/// Characters of one file with conventions, and of all of them.
const CONVENTION: usize = 16_000;
const ALL_CONVENTIONS: usize = 24_000;

/// The team's conventions for the review prompt, from the contents by path.
pub fn conventions(files: &BTreeMap<String, String>) -> String {
    sections(files, CONVENTIONS)
}

/// Where the folders of these files can have their own `AGENTS.md`, the outer
/// ones first.
pub fn folder_rules(paths: &[String]) -> Vec<String> {
    // shortcut: 40 folders, raise it if larger pull requests miss rules.
    const FOLDERS: usize = 40;
    let folders: BTreeSet<_> = paths
        .iter()
        .flat_map(|path| path.match_indices('/').map(|(end, _)| &path[..end]))
        .map(|folder| (folder.matches('/').count(), folder))
        .collect();
    let folders = folders.into_iter().take(FOLDERS);
    folders.map(|(_, f)| format!("{f}/AGENTS.md")).collect()
}

/// The conventions of single folders, by path. The inner ones come first, as they
/// say more about the files and the room is limited.
pub fn folder_conventions(files: &BTreeMap<String, String>) -> String {
    let mut paths: Vec<_> = files.keys().map(String::as_str).collect();
    paths.sort_by_key(|path| std::cmp::Reverse(path.matches('/').count()));
    let text = sections(files, paths);
    if text.is_empty() {
        return text;
    }
    format!("Each of these only applies to files in its folder.\n\n{text}")
}

fn sections<'a>(
    files: &BTreeMap<String, String>,
    paths: impl IntoIterator<Item = &'a str>,
) -> String {
    let mut sections: Vec<String> = vec![];
    let mut used = 0;
    for path in paths {
        let mut rules = files.get(path).map(|t| rules_in(t)).unwrap_or_default();
        if rules.is_empty() {
            continue;
        }
        if let Some((end, _)) = rules.char_indices().nth(CONVENTION) {
            rules.truncate(end);
            rules.push_str("\n…(truncated)");
        }
        let section = format!("### From `{path}`\n\n{rules}");
        used += section.chars().count();
        if used > ALL_CONVENTIONS {
            break;
        }
        sections.push(section);
    }
    sections.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dataweave_is_indexed() {
        let scope = Scope::new(&["old/*".into()]).unwrap();
        assert!(scope.contains("src/main/resources/map.dwl"));
        assert!(!scope.contains("old/map.dwl"));
    }

    #[test]
    fn files_without_a_summary_do_not_hide_the_others() {
        let mut files: BTreeMap<_, _> = (0..40)
            .map(|n| (format!("a/{n:02}.rs"), String::new()))
            .collect();
        files.insert("a/last.rs".into(), "Adds totals".into());
        let found = folders(&files, None);
        assert_eq!(found[0][0].described, ["- last.rs: Adds totals"]);
    }

    #[test]
    fn inner_folders_come_first() {
        let paths = ["a/b/x.rs", "a/y.rs", "z.rs"].map(String::from);
        let found = folder_rules(&paths);
        assert_eq!(found, ["a/AGENTS.md", "a/b/AGENTS.md"]);
        let files = found.into_iter().map(|path| (path, "Be kind".into()));
        let text = folder_conventions(&files.collect());
        assert!(text.find("`a/b/AGENTS.md`") < text.find("`a/AGENTS.md`"));
        assert_eq!(folder_conventions(&BTreeMap::new()), "");
    }
}
