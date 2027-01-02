//! What a model gets when it looks around in the repository. The caller reads
//! the files.
use super::{
    DATA,
    prompt::{language, redact},
    select::globs,
    symbols::{Symbol, symbols},
};
use globset::GlobSet;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// Characters in one part of a file.
const WINDOW: usize = 12_000;
/// Characters of all results for one request of the review.
pub const TOTAL: usize = 80_000;
pub(super) const HITS: usize = 30;
const LINE: usize = 240;
/// Files a search reads one by one if they could not be read together.
pub const SCANNED: usize = 40;
/// Characters of code shown around the matches of one search.
const AROUND: usize = 8_000;
/// Longer functions are cut to the lines near the match.
const WHOLE: usize = 60;
const NEAR: usize = 15;
pub const SPENT: &str =
    "[tool budget exhausted — no more tool calls accepted; submit your review now]";
pub const EARLY: &str = "[error: not submitted, as you had not seen the answers to your other calls. Read them, then submit again in a call of its own]";
pub const PROSE: &str = "Your previous response was prose, not a tool call. Call `submit_review` now with the findings you have. Do not answer in prose.";

#[derive(Deserialize)]
pub(crate) struct Texts {
    /// For reading, searching and submitting.
    definitions: Value,
    instructions: String,
    submit: String,
    second_look: String,
    skip_extensions: Vec<String>,
    skip_folders: Vec<String>,
    pub(super) tests: Vec<String>,
    /// Words that say nothing about which file holds a match.
    common: Vec<String>,
}

impl Texts {
    /// Whether this lowercase path looks like a test.
    pub(crate) fn is_test(&self, path: &str) -> bool {
        // The hints start at a folder, and leave out how Python names its tests.
        let path = format!("/{path}");
        path.contains("/test_") || self.tests.iter().any(|hint| path.contains(hint))
    }
}

pub fn definitions() -> &'static Value {
    &DATA.tools.definitions
}

/// For the end of the first system message.
pub fn instructions(turns: usize) -> String {
    let text = &DATA.tools.instructions;
    text.replace("{turns}", &turns.to_string())
}

/// Ends the investigation. `limit` means that the model used all its turns.
pub fn submit(limit: bool) -> String {
    let lead = if limit {
        "You have reached the tool-call limit. "
    } else {
        ""
    };
    format!("{lead}{}", DATA.tools.submit)
}

/// Asks a model that submitted its review for what it left out.
pub fn second_look() -> &'static str {
    &DATA.tools.second_look
}

/// File content as a model may see it.
pub fn clean(content: &str) -> String {
    redact(content)
}

fn cut(text: &str, max: usize) -> (&str, bool) {
    match text.char_indices().nth(max) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
    }
}

/// Models also send numbers as text.
fn number(value: &Value) -> Option<usize> {
    let n = match value {
        Value::String(text) => text.trim().parse().ok()?,
        value => value
            .as_u64()
            .or_else(|| value.as_f64().map(|n| n as u64))?,
    };
    usize::try_from(n).ok().filter(|n| *n > 0)
}

pub fn missing(path: &str, tree: &BTreeSet<String>) -> String {
    let part = path.to_lowercase();
    let close = tree.iter().filter(|p| p.to_lowercase().contains(&part));
    let close: Vec<_> = close.take(5).map(String::as_str).collect();
    let hint = if close.is_empty() {
        String::new()
    } else {
        format!(" Did you mean: {}?", close.join(", "))
    };
    format!("[file not found at PR head: `{path}`.{hint}]")
}

/// The lines the model asked for, as far as they fit.
pub fn window(path: &str, content: &str, args: &Value) -> String {
    let lines: Vec<_> = content.split('\n').collect();
    let total = lines.len();
    let first = number(&args["start_line"]).unwrap_or(1);
    if first > total {
        return format!("[`{path}` has {total} lines; `start_line` {first} is past the end]");
    }
    let last = number(&args["end_line"]).unwrap_or(total);
    let last = last.clamp(first, total);
    let mut shown = vec![];
    let mut used = 0;
    let mut long = false;
    for (i, line) in lines[first - 1..last].iter().enumerate() {
        let mut text = format!("{:>5}  {line}", first + i);
        if let (start, true) = cut(&text, WINDOW) {
            text = format!("{start}…");
            long = true;
        }
        let size = text.chars().count() + 1;
        if used + size > WINDOW && !shown.is_empty() {
            long = false;
            break;
        }
        used += size;
        shown.push(text);
        if long {
            break;
        }
    }
    let end = first + shown.len() - 1;
    let note = if long && end == total {
        format!("\n... [truncated: line {end} is too long to show in full]")
    } else if end < last || long {
        format!(
            "\n... [truncated: window capped at line {end} of {total}; call read_file with start_line={} to continue]",
            end + 1
        )
    } else if first > 1 || end < total {
        format!("\n... [showing lines {first}-{end} of {total}]")
    } else {
        String::new()
    };
    format!("`{path}`:\n```\n{}{note}\n```", shown.join("\n"))
}

pub struct Search {
    pattern: String,
    regex: Regex,
    glob: Option<GlobSet>,
    /// Look at the names of files and not at their content.
    pub names: bool,
}

/// A function or type to read by its name.
pub struct Named {
    /// Plain or `Type.method`.
    pub(super) name: String,
    /// Finds the files that mention it.
    pub search: Search,
}

/// After a line that is longer than `LINE`.
const CUT: &str = "… [line cut]";
/// More places that are only named.
const OTHERS: usize = 10;

impl Named {
    /// Fails with a text for the model.
    pub fn new(args: &Value) -> Result<Self, String> {
        let name = args["name"].as_str().unwrap_or_default().trim();
        let name = name
            .trim_end_matches("()")
            .replace("::", ".")
            .replace('#', ".");
        // Without modules or packages in front.
        let mut parts: Vec<_> = name.rsplit('.').take(2).collect();
        parts.reverse();
        let known = |part: &&str| {
            let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
            !part.is_empty() && part.chars().all(word)
        };
        if !parts.iter().all(known) {
            return Err("[error: `name` must be a function or type, or `Type.method`]".into());
        }
        let pattern = regex::escape(parts[parts.len() - 1]);
        Ok(Self {
            name: parts.join("."),
            search: Search::new(&json!({"pattern":pattern}))?,
        })
    }

    /// Its definitions in these files, as far as they fit.
    pub fn read<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
        mut left_out: usize,
    ) -> String {
        let plain = self.name.rsplit('.').next().unwrap_or_default();
        let mut exact = vec![];
        // The type may be a module, or one the patterns do not know.
        let mut alike = vec![];
        for (path, content) in files {
            let Some(content) = content else {
                // Others hold no code.
                left_out += usize::from(!language(path).is_empty());
                continue;
            };
            if !content.contains(plain) {
                continue;
            }
            for symbol in symbols(content, language(path)) {
                if symbol.is(&self.name) {
                    exact.push((path, content, symbol));
                } else if symbol.is(plain) {
                    alike.push((path, content, symbol));
                }
            }
        }
        let mut parts = vec![];
        // A type starts with a capital, and a module does not matter.
        if exact.is_empty()
            && !alike.is_empty()
            && let Some((owner, _)) = self.name.rsplit_once('.')
            && owner.starts_with(char::is_uppercase)
        {
            parts.push(format!(
                "[no `{plain}` found in `{owner}`; others of that name:]"
            ));
        }
        let noted = parts.len();
        let found = if exact.is_empty() { alike } else { exact };
        if found.is_empty() {
            let more = match left_out {
                0 => String::new(),
                n => format!(", but {n} files were not read"),
            };
            return format!(
                "[no function or type `{}` found{more}; try `grep_repo`]",
                self.name
            );
        }
        let mut others = vec![];
        let mut left = WINDOW;
        let (mut of, mut all) = ("", vec![]);
        for (path, content, symbol) in found {
            if of != path {
                (of, all) = (path, content.split('\n').collect());
            }
            let mut end = symbol.end.min(all.len());
            let mut part = excerpt(path, &all, symbol.start, end, "", &symbol);
            if parts.len() == noted && part.chars().count() > left {
                let mut size = 0;
                let fits = all[symbol.start - 1..end].iter().take_while(|line| {
                    // With the line number, and the mark of a cut line.
                    let long = line.chars().count();
                    size += long.min(LINE) + 8 + if long > LINE { CUT.chars().count() } else { 0 };
                    size <= left
                });
                end = symbol.start + fits.count() - 1;
                part = excerpt(path, &all, symbol.start, end, "", &symbol);
                part += &format!(
                    "\n... [cut: it ends at line {}; call read_file with start_line={} to continue]",
                    symbol.end,
                    end + 1
                );
                left = 0;
            }
            let size = part.chars().count();
            if parts.len() == noted || size <= left {
                left = left.saturating_sub(size);
                parts.push(part);
            } else {
                others.push(format!("{path}:{}", symbol.start));
            }
        }
        if !others.is_empty() {
            let rest = match others.len().saturating_sub(OTHERS) {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            others.truncate(OTHERS);
            let places = others.join(", ");
            parts.push(format!(
                "Also defined at {places}{rest}. Pass `path` to see one."
            ));
        }
        if left_out > 0 {
            parts.push(format!("[{left_out} files were not read]"));
        }
        parts.join("\n\n")
    }
}

/// Whether searches look at this file.
pub fn searchable(path: &str) -> bool {
    let texts = &DATA.tools;
    !texts.skip_extensions.iter().any(|end| path.ends_with(end))
        && !texts.skip_folders.iter().any(|dir| path.contains(dir))
}

fn extension(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or_default();
    name.rfind('.')
        .map(|dot| name[dot..].to_lowercase())
        .unwrap_or_default()
}

fn folders(path: &str) -> Vec<&str> {
    let mut parts: Vec<_> = path.split('/').collect();
    parts.pop();
    parts
}

impl Search {
    /// Fails with a text for the model.
    pub fn new(args: &Value) -> Result<Self, String> {
        let pattern = args["pattern"].as_str().unwrap_or_default();
        if pattern.is_empty() {
            return Err("[error: missing `pattern` argument]".into());
        }
        let names = args["path_only"] == true;
        let regex = match Regex::new(pattern) {
            Err(_) if names => Regex::new(&regex::escape(pattern)),
            other => other,
        };
        let regex = regex.map_err(|_| {
            format!("[invalid regex `{pattern}`: it must be valid and without look-around or backreferences]")
        })?;
        let glob = match args["path_glob"].as_str().filter(|s| !s.is_empty()) {
            Some(glob) => {
                // Without a folder, it means a file name in any folder.
                let anywhere = if glob.contains('/') { "" } else { "**/" };
                let found = globs(&[format!("{anywhere}{glob}")]);
                Some(found.map_err(|_| format!("[invalid `path_glob` `{glob}`]"))?)
            }
            None => None,
        };
        Ok(Self {
            pattern: pattern.into(),
            regex,
            glob,
            names,
        })
    }

    fn wants(&self, path: &str) -> bool {
        self.glob.as_ref().is_none_or(|glob| glob.is_match(path))
    }

    pub fn paths(&self, tree: &BTreeSet<String>) -> String {
        let found = tree
            .iter()
            .filter(|p| self.wants(p) && self.regex.is_match(p));
        let found: Vec<_> = found.take(HITS).map(|p| format!("- `{p}`")).collect();
        if found.is_empty() {
            return format!(
                "[no path matches for `{}`; `path_only` looks at file names only, leave it out to search their content]",
                self.pattern
            );
        }
        format!("Path matches:\n{}", found.join("\n"))
    }

    /// Tells the model why there is no file to search, if that is so.
    pub fn nowhere(&self, tree: &BTreeSet<String>) -> Option<String> {
        let wanted: Vec<_> = tree.iter().filter(|p| self.wants(p)).collect();
        if wanted.iter().any(|p| searchable(p)) {
            return None;
        }
        let some: Vec<_> = wanted.iter().take(5).map(|p| format!("`{p}`")).collect();
        let why = if some.is_empty() {
            "no file matches `path_glob`".into()
        } else {
            format!("searches skip {}, use `read_file` instead", some.join(", "))
        };
        Some(format!(
            "[no content matches for `{}`: {why}]",
            self.pattern
        ))
    }

    /// The files to search, the most likely ones first: named like the pattern,
    /// then close to the changed files.
    pub fn ranked(&self, tree: &BTreeSet<String>, changed: &[String]) -> Vec<String> {
        static WORD: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[A-Za-z_][A-Za-z0-9_]{3,}").unwrap());
        let texts = &DATA.tools;
        let words: BTreeSet<_> = WORD
            .find_iter(&self.pattern)
            .map(|word| word.as_str().to_lowercase())
            .filter(|word| !texts.common.contains(word))
            .collect();
        let near: BTreeSet<_> = changed.iter().map(|path| folders(path)).collect();
        let extensions: BTreeSet<_> = changed.iter().map(|path| extension(path)).collect();
        let score = |path: &str| {
            let own = folders(path);
            let shared = near.iter().map(|other| {
                let same = own.iter().zip(other).take_while(|(a, b)| a == b).count();
                same + usize::from(own == *other)
            });
            let mut score = shared.max().unwrap_or(0).min(4) as i32;
            let kind = extension(path);
            score += i32::from(!kind.is_empty() && extensions.contains(&kind));
            let path = path.to_lowercase();
            score -= i32::from(texts.is_test(&path));
            let name = path.rsplit('/').next().unwrap_or_default();
            score
                + if words.iter().any(|word| name.contains(word)) {
                    6
                } else if words.iter().any(|word| path.contains(word)) {
                    2
                } else {
                    0
                }
        };
        let readable = tree.iter().filter(|p| self.wants(p) && searchable(p));
        let mut ranked: Vec<_> = readable.map(|path| (-score(path), path)).collect();
        ranked.sort();
        ranked.into_iter().map(|(_, path)| path.clone()).collect()
    }

    /// Matching lines, given what could be read of the files, and the code
    /// around them if they are few.
    pub fn lines<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
        left_out: usize,
    ) -> String {
        let mut hits = vec![];
        let mut places = vec![];
        let (mut found, mut scanned) = (0, 0);
        for (path, content) in files {
            scanned += 1;
            let Some(content) = content else { continue };
            let mut lines = vec![];
            for (i, line) in content.split('\n').enumerate() {
                if !self.regex.is_match(line) {
                    continue;
                }
                found += 1;
                if hits.len() < HITS {
                    let (text, long) = cut(line.trim(), LINE);
                    let more = if long { "…" } else { "" };
                    hits.push(format!("{path}:{}: {text}{more}", i + 1));
                    lines.push(i + 1);
                }
            }
            if !lines.is_empty() {
                places.push((path, content, lines));
            }
        }
        let more = match left_out {
            0 => String::new(),
            n => format!("; {n} more files not scanned — narrow with `path_glob`"),
        };
        if hits.is_empty() {
            return format!(
                "[no content matches for `{}` (scanned {scanned} files{more})]",
                self.pattern
            );
        }
        let (first, around) = if found > HITS {
            (format!(" showing first {HITS} of {found}"), String::new())
        } else {
            (String::new(), around(&places))
        };
        format!(
            "Content matches (scanned {scanned} files{more}):{first}\n{}{around}",
            hits.join("\n")
        )
    }
}

/// These lines of a file, from 1.
fn excerpt(
    path: &str,
    all: &[&str],
    start: usize,
    end: usize,
    label: &str,
    symbol: &Symbol,
) -> String {
    let lines = all[start - 1..end].iter().enumerate();
    let lines = lines.map(|(i, line)| {
        let (text, long) = cut(line, LINE);
        let more = if long { CUT } else { "" };
        format!("{:>5}  {text}{more}", start + i)
    });
    let lines = lines.collect::<Vec<_>>().join("\n");
    let dot = if symbol.owner.is_empty() { "" } else { "." };
    let name = format!("{}{dot}{}", symbol.owner, symbol.name);
    format!("`{path}` lines {start}-{end}, {label}`{name}`:\n```\n{lines}\n```")
}

/// These lines of files, each on a line of its own.
pub(super) fn listed(places: &[(&str, &str, Vec<usize>)], most: usize) -> String {
    let mut text = String::new();
    let mut left = most;
    for (path, content, hits) in places {
        let all: Vec<_> = content.split('\n').collect();
        for hit in hits.iter().take(left) {
            let (line, long) = cut(all[hit - 1].trim(), LINE);
            let more = if long { "…" } else { "" };
            text += &format!("\n{path}:{hit}: {line}{more}");
        }
        left = left.saturating_sub(hits.len());
    }
    let total: usize = places.iter().map(|(_, _, hits)| hits.len()).sum();
    if total > most {
        text += &format!("\nand {} more", total - most);
    }
    text
}

/// The functions or types that hold these lines, as far as they fit.
pub(super) fn around(places: &[(&str, &str, Vec<usize>)]) -> String {
    let mut parts = String::new();
    let mut left = AROUND;
    for (path, content, hits) in places {
        let all: Vec<_> = content.split('\n').collect();
        let symbols = symbols(content, language(path));
        // The last line shown of this file.
        let mut shown = 0;
        for &hit in hits.iter() {
            // The innermost one starts last.
            let holds = |s: &&Symbol| s.start <= hit && hit <= s.end;
            let Some(symbol) = symbols.iter().rfind(holds) else {
                continue;
            };
            if hit <= shown {
                continue;
            }
            let (mut start, mut end) = (symbol.start, symbol.end.min(all.len()));
            if end - start >= WHOLE {
                start = start.max(hit.saturating_sub(NEAR));
                end = end.min(hit + NEAR);
            }
            start = start.max(shown + 1);
            let part = format!("\n\n{}", excerpt(path, &all, start, end, "in ", symbol));
            let size = part.chars().count();
            if size <= left {
                left -= size;
                parts += &part;
                shown = end;
            }
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_functions_around_matches() {
        let body = "    step();\n".repeat(100);
        let source = format!(
            "use a::cart;\n\nfn one() {{\n    cart();\n    cart();\n}}\n\nfn long() {{\n{body}    cart();\n{body}}}\n"
        );
        let search = Search::new(&json!({"pattern":"cart"})).unwrap();
        let answer = search.lines([("a.rs", Some(source.as_str())), ("b.bin", None)], 0);
        assert!(answer.starts_with("Content matches (scanned 2 files):\na.rs:1: use a::cart;"));
        // Once for both matches in it, and nothing for the import.
        assert_eq!(answer.matches("in `one`").count(), 1);
        assert!(answer.contains("`a.rs` lines 3-6, in `one`:\n```\n    3  fn one() {"));
        assert!(answer.contains("`a.rs` lines 94-124, in `long`"));
        assert_eq!(answer.matches("```").count(), 4);

        let search = Search::new(&json!({"pattern":"step"})).unwrap();
        let answer = search.lines([("a.rs", Some(source.as_str()))], 3);
        let head = "Content matches (scanned 1 files; 3 more files not scanned — narrow with `path_glob`): showing first 30 of 200\n";
        assert!(answer.starts_with(head) && !answer.contains("```"));
    }

    #[test]
    fn reads_functions_by_name() {
        let body = "    step();\n".repeat(2000);
        let source = format!(
            "struct Cart;\nimpl Cart {{\n    fn add() {{\n    }}\n}}\nfn add() {{\n{body}}}\n"
        );
        let read = |name: &str| {
            let named = Named::new(&json!({"name":name})).unwrap();
            named.read([("a.rs", Some(source.as_str())), ("b.bin", None)], 0)
        };
        let method = "`a.rs` lines 3-4, `Cart.add`:\n```\n    3      fn add() {\n    4      }\n```";
        assert_eq!(read("shop::Cart::add()"), method);
        // Both, but only the first is shown whole.
        let both = read("add");
        assert!(both.starts_with(method));
        assert!(both.ends_with("Also defined at a.rs:6. Pass `path` to see one."));
        // Not a type here, so the module is ignored.
        assert!(read("shop.add").starts_with(method));
        assert!(read("nothing").starts_with("[no function or type `nothing` found; try"));
        for bad in ["", "a b", "Cart.", "fn(.*)"] {
            assert!(Named::new(&json!({"name":bad})).is_err(), "{bad}");
        }
        let long = format!("fn long() {{\n{body}}}\n");
        let named = Named::new(&json!({"name":"long"})).unwrap();
        let cut = named.read([("a.rs", Some(long.as_str()))], 0);
        assert!(cut.chars().count() < WINDOW + 200 && cut.contains("[cut: it ends at line 2002;"));

        let other = read("Other.add");
        assert!(other.starts_with("[no `add` found in `Other`; others of that name:]\n\n`a.rs`"));

        // Lines that are cut take more room than they seem to.
        let wide = format!(
            "fn wide() {{\n{}}}\n",
            format!("{}\n", "x".repeat(300)).repeat(47)
        );
        let named = Named::new(&json!({"name":"wide"})).unwrap();
        let cut = named.read([("a.rs", Some(wide.as_str()))], 0);
        assert!(cut.contains("[cut: it ends at line 49; call read_file with start_line=4"));

        let source = "impl<T> fmt::Display for shop::Cart<T> {\n    fn fmt() {\n    }\n}\n";
        let named = Named::new(&json!({"name":"Cart.fmt"})).unwrap();
        let found = named.read([("a.rs", Some(source))], 0);
        assert!(found.starts_with("`a.rs` lines 2-3, `Cart.fmt`:"));

        let source = format!(
            "pub trait Open {{\n    fn open(&self) {{\n        \"{}\";\n    }}\n}}\n",
            "x".repeat(300)
        );
        let files = [
            ("a.rs", Some(source.as_str())),
            ("late.rs", None),
            ("b.bin", None),
        ];
        let named = Named::new(&json!({"name":"Open.open"})).unwrap();
        let found = named.read(files, 2);
        assert!(found.starts_with("`a.rs` lines 2-4, `Open.open`:"));
        assert!(found.contains("x… [line cut]\n") && found.ends_with("[3 files were not read]"));
    }

    #[test]
    fn a_cut_last_line_does_not_send_the_model_past_the_end() {
        let long = "x".repeat(WINDOW + 1);
        let shown = window(
            "a",
            &format!("one\n{long}"),
            &serde_json::json!({"start_line":2}),
        );
        assert!(shown.contains("line 2 is too long") && !shown.contains("start_line"));
        let shown = window("a", &format!("{long}\ntwo"), &serde_json::json!({}));
        assert!(shown.contains("start_line=2"));
    }
}
