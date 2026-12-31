//! Lets the model read and search the repository at the reviewed commit.
use crate::{fetch::unpacked, git::Branch, github::Target};
use futures_util::future::join_all;
use mithrandiff_core::{
    calls::Crates,
    review::{
        Config, Plan,
        before::Originals,
        tools::{Named, SCANNED, Search, clean, missing, searchable, window},
    },
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::OnceCell;

/// Files read at once by a search.
const READS: usize = 8;
/// Longest file the model can see, in bytes.
pub(crate) const LONGEST: usize = 4 * 1024 * 1024;
/// A review does not wait longer for the download of the whole repository.
const DOWNLOAD: Duration = Duration::from_secs(120);

pub(crate) enum Source<'a> {
    Github(&'a Target<'a>),
    Branch(&'a Branch),
    /// The contents by path.
    Files(&'a BTreeMap<String, String>),
}

impl Source<'_> {
    pub async fn read(&self, path: &str) -> Option<String> {
        match self {
            Source::Branch(branch) => branch.read(path).await,
            Source::Github(target) => target.file(path).await.ok(),
            Source::Files(files) => files.get(path).cloned(),
        }
    }
}

type Content = Option<Arc<str>>;

/// Shared by all requests of a review, so that each file is only read once.
pub(crate) struct Tools<'a> {
    source: Source<'a>,
    changed: Vec<String>,
    originals: Arc<Originals>,
    /// How often the model may ask for something.
    pub turns: usize,
    /// Whether the security pass may use them too.
    pub security: bool,
    /// Whether to ask for findings the review held back.
    pub second_look: bool,
    /// Characters of a whole conversation.
    pub room: usize,
    tree: OnceCell<BTreeSet<String>>,
    /// Set once the first search tried to read everything.
    all: OnceCell<()>,
    files: Mutex<HashMap<String, Content>>,
}

impl<'a> Tools<'a> {
    pub fn new(source: Source<'a>, config: &Config, plan: &Plan) -> Option<Self> {
        let changed = plan.changed().to_vec();
        (config.review.agentic_tools && !changed.is_empty()).then(|| Self {
            source,
            changed,
            originals: plan.originals(),
            turns: config.review.agentic_max_hops,
            security: config.review.security_agentic,
            second_look: config.review.second_look,
            room: config.llm.max_context_tokens.saturating_mul(4),
            tree: OnceCell::new(),
            all: OnceCell::new(),
            files: Mutex::default(),
        })
    }

    /// Empty if the files cannot be listed. They can still be read by name.
    async fn tree(&self) -> &BTreeSet<String> {
        let list = async || match &self.source {
            Source::Branch(branch) => branch.files.keys().cloned().collect(),
            Source::Files(files) => files.keys().cloned().collect(),
            Source::Github(target) => {
                let at = target.snapshot();
                let found = target.github.files(&target.pr.repo, &at, target.token);
                found.await.unwrap_or_else(|reason| {
                    eprintln!(
                        "Mithrandiff cannot search {}#{}: {reason}",
                        target.pr.repo, target.pr.number
                    );
                    BTreeSet::new()
                })
            }
        };
        self.tree.get_or_init(list).await
    }

    /// Reads every file a search may look at. What is missing after that is
    /// read one by one.
    async fn load(&self, tree: &BTreeSet<String>) {
        let load = async || {
            let wanted = tree.iter().filter(|path| searchable(path));
            let found = match &self.source {
                Source::Branch(branch) => branch.read_all(wanted).await,
                Source::Files(files) => Ok(wanted
                    .map(|path| (path.clone(), files.get(path).cloned()))
                    .collect()),
                Source::Github(target) => {
                    let at = target.snapshot();
                    let wanted = wanted.map(|path| (path.clone(), LONGEST)).collect();
                    let packed = target.github.download(&target.pr.repo, &at, target.token);
                    // Not around unpacking, which would go on without us.
                    match tokio::time::timeout(DOWNLOAD, packed).await {
                        Ok(Ok(packed)) => unpacked(packed, wanted).await,
                        Ok(Err(reason)) => Err(reason),
                        Err(_) => Err("the archive took too long"),
                    }
                }
            };
            let cleaned = match found {
                Ok(found) => tokio::task::spawn_blocking(move || {
                    let clean = |text: String| Arc::from(clean(&text));
                    let found = found.into_iter();
                    found
                        .map(|(path, text)| (path, text.map(clean)))
                        .collect::<Vec<(String, Content)>>()
                })
                .await
                .map_err(|_| "could not read the files"),
                Err(reason) => Err(reason),
            };
            match cleaned {
                Ok(cleaned) => self.files.lock().unwrap().extend(cleaned),
                Err(reason) => eprintln!("Mithrandiff searches only some files: {reason}"),
            }
        };
        self.all.get_or_init(load).await;
    }

    async fn read(&self, path: &str) -> Content {
        if let Some(known) = self.files.lock().unwrap().get(path) {
            return known.clone();
        }
        let content = self.source.read(path).await;
        let content: Content = content.map(|text| clean(&text).into());
        let mut files = self.files.lock().unwrap();
        files.insert(path.to_owned(), content.clone());
        content
    }

    /// What a search looks at, the most likely files first, and how many are left out.
    async fn gather(
        &self,
        tree: &BTreeSet<String>,
        search: &Search,
    ) -> (Vec<(String, Content)>, usize) {
        self.load(tree).await;
        let paths = search.ranked(tree, &self.changed);
        let unread: Vec<_> = {
            let files = self.files.lock().unwrap();
            let unread = paths.iter().filter(|path| !files.contains_key(*path));
            unread.collect()
        };
        let left_out = unread.len().saturating_sub(SCANNED);
        for paths in unread[..unread.len() - left_out].chunks(READS) {
            join_all(paths.iter().map(|path| self.read(path))).await;
        }
        let found: Vec<(String, Content)> = {
            let files = self.files.lock().unwrap();
            let known = |path: String| files.get(&path).cloned().map(|text| (path, text));
            paths.into_iter().filter_map(known).collect()
        };
        (found, left_out)
    }

    /// The answer for the model, which also explains what went wrong.
    pub async fn run(&self, name: &str, args: &Value) -> String {
        match name {
            "read_file" => {
                let Some(path) = args["path"].as_str().filter(|s| !s.is_empty()) else {
                    return "[error: missing `path` argument]".into();
                };
                // A file that did not change is still what it was.
                if args["before"] == true
                    && let Some(current) = self.originals.current(path)
                {
                    // Not from memory, as hidden secrets would not match the diff.
                    let now = self.source.read(current).await;
                    return match self.originals.content(path, now.as_deref()) {
                        Ok(text) => window(path, &clean(&text), args),
                        Err(answer) => answer,
                    };
                }
                let tree = self.tree().await;
                if !tree.is_empty() && !tree.contains(path) {
                    return missing(path, tree);
                }
                match self.read(path).await {
                    Some(content) => window(path, &content, args),
                    None => format!("[failed to read `{path}`]"),
                }
            }
            "read_symbol" => {
                let named = match Named::new(args) {
                    Ok(named) => named,
                    Err(answer) => return answer,
                };
                if !(args["path"].is_null() || args["path"].is_string()) {
                    return "[error: `path` must be a string]".into();
                }
                let tree = self.tree().await;
                let (found, left_out) = match args["path"].as_str().filter(|s| !s.is_empty()) {
                    Some(path) if !tree.is_empty() && !tree.contains(path) => {
                        return missing(path, tree);
                    }
                    Some(path) => match self.read(path).await {
                        None => return format!("[failed to read `{path}`]"),
                        content => (vec![(path.to_owned(), content)], 0),
                    },
                    None if tree.is_empty() => {
                        return "[repo tree not loaded; pass `path`]".into();
                    }
                    None => self.gather(tree, &named.search).await,
                };
                let answer = tokio::task::spawn_blocking(move || {
                    let files = found.iter();
                    named.read(
                        files.map(|(path, text)| (&**path, text.as_deref())),
                        left_out,
                    )
                });
                answer
                    .await
                    .unwrap_or_else(|_| "[error: the search failed]".into())
            }
            "find_callers" => {
                let named = match Named::new(args) {
                    Ok(named) => named,
                    Err(answer) => return answer,
                };
                let only = match &args["path"] {
                    Value::Null => None,
                    Value::String(path) => Some(path.clone()).filter(|path| !path.is_empty()),
                    _ => return "[error: `path` must be a string]".into(),
                };
                let tree = self.tree().await;
                if tree.is_empty() {
                    return "[search unavailable: repo tree not loaded]".into();
                }
                if let Some(path) = only.as_ref().filter(|path| !tree.contains(*path)) {
                    return missing(path, tree);
                }
                let repo = match &self.source {
                    Source::Github(target) => target.pr.repo.as_str(),
                    _ => "",
                };
                let crates = Crates::new(repo, tree.iter().map(String::as_str));
                // First, as a search can leave it out.
                if let Some(path) = &only {
                    self.load(tree).await;
                    self.read(path).await;
                }
                let (found, left_out) = self.gather(tree, &named.search).await;
                let answer = tokio::task::spawn_blocking(move || {
                    let files = found.iter();
                    let files = files.map(|(path, text)| (&**path, text.as_deref()));
                    named.callers(files, only.as_deref(), &crates, left_out)
                });
                answer
                    .await
                    .unwrap_or_else(|_| "[error: the search failed]".into())
            }
            "grep_repo" => {
                let search = match Search::new(args) {
                    Ok(search) => search,
                    Err(answer) => return answer,
                };
                let tree = self.tree().await;
                if tree.is_empty() {
                    return "[grep unavailable: repo tree not loaded]".into();
                }
                if search.names {
                    return search.paths(tree);
                }
                if let Some(answer) = search.nowhere(tree) {
                    return answer;
                }
                let (found, left_out) = self.gather(tree, &search).await;
                let answer = tokio::task::spawn_blocking(move || {
                    let files = found.iter();
                    search.lines(
                        files.map(|(path, text)| (&**path, text.as_deref())),
                        left_out,
                    )
                });
                answer
                    .await
                    .unwrap_or_else(|_| "[error: the search failed]".into())
            }
            _ => format!("[error: unknown tool `{name}`]"),
        }
    }
}
