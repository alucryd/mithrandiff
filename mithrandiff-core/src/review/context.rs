//! What a review learns from the code index about files the diff only names.
use super::{
    DATA, language,
    recent::Lines,
    symbols::{Symbol, symbols},
};
use crate::links::Edge;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

/// Files to read for one review.
const SOURCES: usize = 20;

#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub summary: String,
    /// Signature or name, and description.
    pub symbols: Vec<(String, String)>,
    pub imports: Vec<String>,
}

/// Code that uses a changed file, directly or through one other file.
#[derive(Clone, Debug)]
pub struct Dependent {
    pub path: String,
    pub symbols: Vec<String>,
    pub depth: usize,
}

/// The part of the index around the changed files.
#[derive(Clone, Debug, Default)]
pub struct Nearby {
    /// The most used one first.
    pub changed: Vec<String>,
    /// Indexed files, both changed and imported ones.
    pub files: BTreeMap<String, Entry>,
    /// Path, summary and number of files.
    pub folders: Vec<(String, String, i32)>,
    /// By depth and path.
    pub dependents: Vec<Dependent>,
    /// Table that a migration changes, file with a query on it, and the functions there.
    pub queries: Vec<(String, String, Vec<String>)>,
    /// Links from other repositories to this one.
    pub repos: Vec<Edge>,
}

/// Cut after the last line that fits.
pub(super) fn cut(text: &str, chars: usize) -> &str {
    let Some((end, _)) = text.char_indices().nth(chars) else {
        return text;
    };
    let text = &text[..end];
    text.rfind('\n')
        .filter(|&end| end > 0)
        .map_or(text, |end| &text[..end])
}

impl Nearby {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.folders.is_empty()
            && self.dependents.is_empty()
            && self.queries.is_empty()
            && self.repos.iter().all(|edge| edge.refs.is_empty())
    }

    /// Files worth reading, the most important first.
    pub fn sources(&self) -> Vec<String> {
        let mut dependents: Vec<_> = self.dependents.iter().collect();
        dependents.sort_by_key(|d| Reverse(d.symbols.len()));
        let dependents = dependents.into_iter().map(|d| &d.path);
        let mut paths: Vec<_> = self.changed.iter().chain(dependents).cloned().collect();
        paths.sort_by_key(|path| DATA.tools.is_test(&path.to_lowercase()));
        paths.truncate(SOURCES);
        paths
    }

    /// Text for the prompt. `sources` has the contents of [`Self::sources`] that
    /// could be read, in the same order. `touched` is where the diff changes each file.
    pub(super) fn text(
        &self,
        sources: &[(String, String)],
        touched: &BTreeMap<&str, Vec<Lines>>,
        tokens: usize,
    ) -> String {
        if self.is_empty() {
            return String::new();
        }
        let budget = tokens.saturating_mul(4);
        let share = |tenths: usize| budget / 10 * tenths;
        let mut parts = vec!["## Codebase Context\n".to_owned()];

        if !self.folders.is_empty() {
            let mut text = "### Repository Structure\n".to_owned();
            for (path, summary, files) in &self.folders {
                text += &format!("- `{path}/`: {summary} ({files} files)\n");
            }
            parts.push(cut(&text, share(1)).to_owned());
        }

        let (text, shown) = self.code(sources, touched, share(6));
        if !text.is_empty() {
            parts.push(format!("### Source Code\n\n{text}"));
        }

        let describe = |text: &mut String, path: &str, entry: &Entry| {
            *text += &format!("- `{path}`: {}\n", entry.summary);
            for (signature, description) in &entry.symbols {
                *text += &format!("  - `{signature}`: {description}\n");
            }
        };
        let mut changed = String::new();
        let mut imported = String::new();
        let imports: BTreeSet<_> = self
            .changed
            .iter()
            .filter_map(|path| self.files.get(path))
            .flat_map(|entry| &entry.imports)
            .collect();
        for (path, entry) in &self.files {
            if shown.contains(&**path) {
                continue;
            }
            if self.changed.contains(path) {
                describe(&mut changed, path, entry);
                if !entry.imports.is_empty() {
                    changed += &format!("  - Imports: {}\n", entry.imports.join(", "));
                }
            } else if imports.contains(path) {
                describe(&mut imported, path, entry);
            }
        }
        let mut text = String::new();
        for (title, lines) in [
            ("Changed Files", changed),
            ("Related Files (imported by changed files)", imported),
        ] {
            if !lines.is_empty() {
                text += &format!("### {title}\n{lines}\n");
            }
        }
        if !text.is_empty() {
            parts.push(cut(text.trim_end_matches('\n'), share(3)).to_owned() + "\n");
        }

        let dependents = self.dependents.iter();
        let dependents: String = dependents
            .filter(|d| !shown.contains(&*d.path))
            .map(|d| {
                let symbols: Vec<_> = d.symbols.iter().map(|s| format!("`{s}()`")).collect();
                let symbols = symbols.join(", ");
                format!("- `{}` → calls {symbols} (depth {})\n", d.path, d.depth)
            })
            .collect();
        if !dependents.is_empty() {
            parts.push(format!(
                "### Blast Radius (code that depends on changed files)\n{dependents}"
            ));
        }
        let queries = self.queries.iter().map(|(table, path, functions)| {
            // One file can have all queries of a program.
            let more = functions.len().saturating_sub(20);
            let functions = functions.iter().take(20).map(|name| format!("`{name}`"));
            let functions = functions.collect::<Vec<_>>().join(", ");
            let more = if more == 0 {
                String::new()
            } else {
                format!(" and {more} more")
            };
            format!("- `{table}`: `{path}` in {functions}{more}\n")
        });
        let queries: String = queries.collect();
        if !queries.is_empty() {
            parts.push(format!(
                "### Queries on Changed Tables (check them against the new schema)\n{queries}"
            ));
        }
        let repos = self.repos();
        let repos = cut(&repos, share(1));
        shorten(&parts.join("\n"), budget - repos.chars().count()) + repos
    }

    /// Other repositories that may break, or empty.
    fn repos(&self) -> String {
        let used = self.repos.iter().filter(|edge| !edge.refs.is_empty());
        let lines = used.map(|edge| {
            let refs = edge.refs.iter().take(5);
            let refs: Vec<_> = refs.map(|r| format!("`{}` ({})", r.path, r.kind)).collect();
            let (repo, count) = (&edge.source, edge.refs.len());
            format!("- **{repo}** — {count} reference(s): {}", refs.join(", "))
        });
        let lines: Vec<_> = lines.collect();
        if lines.is_empty() {
            return String::new();
        }
        format!(
            "\n\n### Cross-Repo Impact\nOther repositories depend on code in this repo. \
             Breaking changes here may affect:\n{}\n",
            lines.join("\n")
        )
    }

    /// Whole functions and types that fit, and the files they are from. A
    /// dependent only shows what uses the change. What the diff touches goes first,
    /// then what uses it, the rest of the changed files, and tests.
    fn code<'a>(
        &self,
        sources: &'a [(String, String)],
        touched: &BTreeMap<&str, Vec<Lines>>,
        mut room: usize,
    ) -> (String, BTreeSet<&'a str>) {
        struct Block<'a> {
            file: usize,
            path: &'a str,
            start: usize,
            end: usize,
            text: String,
            size: usize,
        }
        let mut found = vec![];
        for (file, (path, source)) in sources.iter().enumerate() {
            let language = language(path);
            let lines: Vec<_> = source.lines().collect();
            let dependent = self.dependents.iter().find(|d| d.path == *path);
            let touched = touched.get(&**path).map_or(&[][..], Vec::as_slice);
            let lowercase = path.to_lowercase();
            let is_test = DATA.tools.is_test(&lowercase);
            let symbols = symbols(source, language);
            for symbol in &symbols {
                if dependent.is_some_and(|d| !d.symbols.iter().any(|s| symbol.is(s))) {
                    continue;
                }
                let (start, end) = (symbol.start, symbol.end);
                let inner = symbols.iter().filter(|other| {
                    start <= other.start
                        && other.end <= end
                        && other.end - other.start < end - start
                });
                let inner: Vec<_> = inner.collect();
                // A change in a method, or a comment above it, does not need the whole type.
                let own = |number: &usize| {
                    let line = lines[number - 1].trim_start();
                    let covers = |other: &&Symbol| (other.start..=other.end).contains(number);
                    !inner.iter().any(covers)
                        && !(line.is_empty() || line.starts_with(['/', '*', '#', '@']))
                };
                // Lines that are gone were between two others, which are not in the range.
                let overlaps = |symbol: &Symbol, &(from, to): &Lines| {
                    from <= symbol.end as u64 && symbol.start as u64 <= to
                };
                let changed = touched.iter().any(|place| {
                    let (from, to) = *place;
                    overlaps(symbol, place)
                        && if inner.is_empty() || to < from {
                            !inner.iter().any(|other| overlaps(other, place))
                        } else {
                            (start.max(from as usize)..=end.min(to as usize)).any(|n| own(&n))
                        }
                });
                let rank = match (dependent, changed) {
                    (Some(_), _) => 2,
                    (None, true) => usize::from(!inner.is_empty()),
                    (None, false) => 3,
                };
                let text = format!(
                    "#### `{path}` — `{}` (lines {start}-{end})\n```{language}\n{}\n```\n",
                    symbol.name,
                    lines[start - 1..end].join("\n")
                );
                let size = text.chars().count();
                let block = Block {
                    file,
                    path,
                    start,
                    end,
                    text,
                    size,
                };
                // Methods before their type, which then replaces them if it fits.
                found.push(((is_test, rank, file, end, Reverse(start)), block));
            }
        }
        found.sort_by_key(|(order, _)| *order);
        let mut chosen: Vec<Block> = vec![];
        for (_, block) in found {
            let holds = |outer: &Block, inner: &Block| {
                outer.file == inner.file && outer.start <= inner.start && inner.end <= outer.end
            };
            if chosen.iter().any(|other| holds(other, &block)) {
                continue;
            }
            let inside = |other: &Block| holds(&block, other);
            let freed: usize = chosen.iter().filter(|b| inside(b)).map(|b| b.size).sum();
            if block.size > room + freed {
                continue;
            }
            room = room + freed - block.size;
            chosen.retain(|other| !inside(other));
            chosen.push(block);
        }
        // Where they are in the code, not how they were chosen.
        chosen.sort_by_key(|block| (block.file, block.start));
        let shown = chosen.iter().map(|block| block.path).collect();
        let texts: Vec<_> = chosen.into_iter().map(|block| block.text).collect();
        (texts.join("\n"), shown)
    }
}

/// The start of a context that is too long, or nothing if hardly any fits.
pub(super) fn shorten(text: &str, chars: usize) -> String {
    const NOTE: &str = "\n\n*(codebase context truncated to fit token budget)*";
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    if chars < 200 {
        return String::new();
    }
    cut(text, chars - NOTE.len()).to_owned() + NOTE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where Python would lose code or show it twice.
    #[test]
    fn shows_each_function_once_and_whole() {
        let class = "class Cart:\n    def total(self):\n        return 1\n";
        let split = "def add(\n    a,\n) -> int:\n    return a\n";
        let long = format!("def long():\n    x = '{}'\n", "é".repeat(900));
        let source = format!("{long}{class}{split}");
        let nearby = Nearby {
            changed: vec!["a.py".into()],
            files: BTreeMap::from([("a.py".into(), Entry::default())]),
            ..Nearby::default()
        };
        let read = |source: &str| vec![("a.py".to_owned(), source.to_owned())];
        let text = nearby.text(&read(&source), &BTreeMap::new(), 300);
        assert_eq!(text.matches("return 1").count(), 1);
        assert!(text.contains("return a"));
        assert!(!text.contains("def long") && !text.contains("Changed Files"));
        // Without any code that fits, the summary has to do.
        assert!(
            nearby
                .text(&read(&long), &BTreeMap::new(), 300)
                .contains("Changed Files")
        );
        assert_eq!(Nearby::default().text(&[], &BTreeMap::new(), 300), "");
    }

    /// The budget goes to what the diff touches, then to its users, and to tests last.
    #[test]
    fn changed_functions_come_before_the_rest() {
        let function = |name: &str| format!("def {name}():\n    x = '{}'\n", "é".repeat(100));
        let class = format!(
            "class Cart:\n    def total(self):\n        return 1\n    def big(self):\n        x = '{}'\n",
            "é".repeat(100)
        );
        let source = |names: &[&str]| names.iter().map(|n| function(n)).collect::<String>();
        let sources = [
            ("tests/test_a.py", source(&["test_a"])),
            ("a.py", source(&["rest", "first"])),
            ("b.py", class),
            ("c.py", source(&["unrelated", "user"])),
        ];
        let sources = sources.map(|(path, text)| (path.to_owned(), text));
        let nearby = Nearby {
            changed: sources[..3].iter().map(|(path, _)| path.clone()).collect(),
            files: BTreeMap::from([("a.py".into(), Entry::default())]),
            dependents: vec![Dependent {
                path: "c.py".into(),
                symbols: vec!["user".into()],
                depth: 1,
            }],
            ..Nearby::default()
        };
        assert_eq!(nearby.sources()[2..], ["c.py", "tests/test_a.py"]);
        let touched = [("tests/test_a.py", 1), ("a.py", 4), ("b.py", 3)];
        let touched = touched.map(|(path, line)| (path, vec![(line, line)]));
        let touched = BTreeMap::from(touched);
        let shown = |room: usize| {
            let (text, _) = nearby.code(&sources, &touched, room);
            let names = ["first", "total", "user", "rest", "big", "test_a"];
            let shown = names
                .into_iter()
                .filter(|n| text.contains(&format!("def {n}(")));
            assert!(!text.contains("unrelated") && text.matches("return 1").count() <= 1);
            assert!(text.chars().count() <= room + 10);
            shown.collect::<Vec<_>>()
        };
        assert_eq!(shown(300), ["first", "total"]);
        assert_eq!(shown(500), ["first", "total", "user"]);
        assert_eq!(shown(700), ["first", "total", "user", "rest"]);
        assert_eq!(shown(850), ["first", "total", "user", "rest", "big"]);
        assert_eq!(shown(2000).len(), 6);

        // The type itself changed, at its declaration or between its methods.
        let source =
            "class Cart:\n    rate = 1\n    # All.\n    def total(self):\n        return 1\n";
        let sources = [
            ("a.py".to_owned(), function("rest")),
            ("b.py".to_owned(), source.to_owned()),
        ];
        for (place, whole) in [
            ((1, 1), true),
            ((2, 2), true),
            ((2, 5), true),
            ((3, 5), false),
            ((5, 5), false),
            ((4, 3), true),
            ((5, 4), false),
        ] {
            let touched = BTreeMap::from([("b.py", vec![place])]);
            let (text, _) = nearby.code(&sources, &touched, 275);
            assert_eq!(text.contains("rate = 1"), whole, "{place:?}");
            assert!(text.matches("return 1").count() == 1 && text.contains("def rest") != whole);
        }
    }

    #[test]
    fn methods_are_found_in_impl_blocks() {
        let source = "struct A(u8);\nimpl A {\n    pub(crate) async fn run(&self) {\n        go()\n    }\n}\nfn b() {\n}\n";
        let found = symbols(source, "rust");
        let lines: Vec<_> = found.iter().map(|s| (s.name, s.start, s.end)).collect();
        assert_eq!(
            lines,
            [("A", 1, 1), ("A", 2, 6), ("run", 3, 5), ("b", 7, 8)]
        );
        assert!(found[2].is("run") && found[2].is("A.run") && !found[2].is("B.run"));
    }

    #[test]
    fn long_text_ends_at_a_line() {
        let text = "é line\n".repeat(100);
        let short = shorten(&text, 300);
        assert!(short.chars().count() <= 300 && short.contains("line\n\n*(codebase"));
        assert_eq!(shorten(&text, 100), "");
        assert_eq!(shorten("short", 5), "short");
    }
}
