//! Who uses a function or type, from the code of the reviewed commit. The index only knows
//! the default branch.
use super::{
    prompt::language,
    symbols::{Symbol, symbols},
    tools::{HITS, Named, around, listed},
};
use crate::{calls, index::Source};
use regex::Regex;
use std::collections::BTreeSet;

struct File<'a> {
    path: &'a str,
    content: &'a str,
    symbols: Vec<Symbol<'a>>,
    /// What it uses of other files, as `calls::places` says. Empty if the code does not say.
    uses: Vec<(String, String, String, usize)>,
}

/// Lines of files, with the content of each.
type Places<'a> = Vec<(&'a str, &'a str, Vec<usize>)>;

/// Files that can use each other's code.
fn family(path: &str) -> &str {
    match language(path) {
        "javascript" => "typescript",
        "c" => "cpp",
        other => other,
    }
}

fn is_comment(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "/*", "* ", "# ", "<!--"]
        .iter()
        .any(|start| line.starts_with(start))
}

fn is_import(line: &str) -> bool {
    let line = line.trim_start();
    let line = line.strip_prefix("pub ").unwrap_or(line);
    ["use ", "import ", "from "]
        .iter()
        .any(|start| line.starts_with(start))
}

/// `Cart` in `Cart::add`, empty for `add`, and None if it belongs to a value.
fn owner(before: &str) -> Option<&str> {
    let Some(before) = before
        .strip_suffix("::")
        .or_else(|| before.strip_suffix('.'))
    else {
        return Some("");
    };
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let owner = &before[before.trim_end_matches(word).len()..];
    (!owner.is_empty()).then_some(owner)
}

/// The files through which others reach this name: those that define it, and those that
/// pass it on.
fn sources<'a>(files: &[File<'a>], defined: BTreeSet<&'a str>, name: &str) -> BTreeSet<&'a str> {
    let mut sources = defined;
    loop {
        let passes_on = |file: &&File| {
            !sources.contains(file.path)
                && file.symbols.iter().all(|symbol| symbol.name != name)
                && file.uses.iter().any(|(from, path, to, _)| {
                    from == name && to == name && sources.contains(&**path)
                })
        };
        let more: Vec<_> = files.iter().filter(passes_on).map(|f| f.path).collect();
        if more.is_empty() {
            return sources;
        }
        sources.extend(more);
    }
}

impl Named {
    /// The code that uses it, as far as it fits. `only` is the file that defines it.
    pub fn callers<'a>(
        &self,
        files: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
        only: Option<&str>,
        crates: &calls::Crates,
        mut left_out: usize,
    ) -> String {
        let (mut of, name) = self.name.rsplit_once('.').unwrap_or(("", &self.name));
        let mut known = vec![];
        for (path, content) in files {
            let Some(content) = content else {
                left_out += usize::from(!language(path).is_empty());
                continue;
            };
            if content.contains(name) {
                let source = Source {
                    path: path.into(),
                    content: content.into(),
                };
                known.push(File {
                    path,
                    content,
                    symbols: symbols(content, language(path)),
                    uses: calls::places(&source, crates),
                });
            }
        }
        let define = |full: &str| -> Vec<(&str, &Symbol)> {
            let files = known
                .iter()
                .filter(|file| only.is_none_or(|path| path == file.path));
            files
                .flat_map(|file| {
                    let own = file.symbols.iter().filter(|symbol| symbol.is(full));
                    own.map(|symbol| (file.path, symbol))
                })
                .collect()
        };
        let mut defined = define(&self.name);
        // The type may be a module.
        if defined.is_empty() && !of.starts_with(char::is_uppercase) {
            defined = define(name);
            of = "";
        }
        // A type and its `impl` are one.
        defined.dedup_by_key(|(path, symbol)| (*path, symbol.owner));
        let own: BTreeSet<_> = defined.iter().map(|(path, _)| *path).collect();
        let sources = sources(&known, own.clone(), name);

        let families: BTreeSet<_> = own.iter().map(|path| family(path)).collect();
        let types: BTreeSet<_> = defined.iter().map(|(_, symbol)| symbol.owner).collect();

        let word = Regex::new(&format!(r"\b{}\b", regex::escape(name))).expect("valid regex");
        let (mut sure, mut unsure): (Places, Places) = Default::default();
        let mut dropped = 0;
        for file in &known {
            let lines = |wanted: &str| -> BTreeSet<usize> {
                let uses = file.uses.iter();
                let uses = uses.filter(|(_, path, to, line)| {
                    to == wanted && *line > 0 && sources.contains(&**path)
                });
                uses.map(|(_, _, _, line)| *line).collect()
            };
            let mut certain = lines(name);
            // `Cart::add` also names the type, which tells it from others in that file.
            if !of.is_empty() {
                certain = &certain & &lines(of);
            }
            let mut others = BTreeSet::new();
            let mut definitions = BTreeSet::new();
            for (i, line) in file.content.split('\n').enumerate() {
                let at = i + 1;
                for found in word.find_iter(line) {
                    let holds = |s: &&Symbol| s.start <= at && at <= s.end;
                    let mut around = file.symbols.iter().filter(holds);
                    let inner = file.symbols.iter().rfind(holds);
                    // The first one in a definition is its name.
                    let named = around.rfind(|s| s.name == name);
                    if named.is_some_and(|s| definitions.insert(s.start))
                        || is_comment(line)
                        || inner.is_none() && is_import(line)
                    {
                        continue;
                    }
                    let before = &line[..found.start()];
                    let owner = owner(before);
                    let is_own = own.contains(file.path)
                        && !before.ends_with(['"', '\'', '`'])
                        && match owner {
                            Some("") => types.contains(""),
                            // Not in another type of this file.
                            Some("Self" | "self" | "this") => {
                                inner.is_some_and(|s| s.owner.is_empty() || types.contains(s.owner))
                            }
                            Some(owner) => owner == of,
                            None => false,
                        };
                    // Of another type.
                    let is_other = owner.is_some_and(|owner| {
                        owner.starts_with(char::is_uppercase)
                            && owner != "Self"
                            && !types.contains(owner)
                    });
                    // Any other lowercase name without a call is a variable or field.
                    let rest = &line[found.end()..];
                    let is_method = before.ends_with(['.', ':']);
                    let is_call = ["(", "::<", "<", "!("].iter().any(|c| rest.starts_with(c))
                        && if types.contains("") {
                            // A function of Rust is not reached with a dot.
                            types.len() > 1 || !file.path.ends_with(".rs") || !before.ends_with('.')
                        } else {
                            is_method
                        };
                    let can_be = is_call || name.starts_with(char::is_uppercase);
                    if is_own {
                        certain.insert(at);
                    } else if defined.is_empty() && !file.symbols.is_empty()
                        || families.contains(family(file.path)) && !is_other && can_be
                    {
                        others.insert(at);
                    } else if families.contains(family(file.path)) {
                        dropped += 1;
                    }
                }
            }
            others.retain(|line| !certain.contains(line));
            for (places, lines) in [(&mut sure, certain), (&mut unsure, others)] {
                if !lines.is_empty() {
                    places.push((file.path, file.content, lines.into_iter().collect()));
                }
            }
        }

        let mut missed = match left_out {
            0 => String::new(),
            n => format!(" {n} files were not read."),
        };
        if dropped > 0 {
            missed += &format!(
                " The name is also in {dropped} place(s) that look like something else; `grep_repo` finds them."
            );
        }
        if sure.is_empty() && unsure.is_empty() {
            return format!("[no use of `{}` found.{missed}]", self.name);
        }
        let places: Vec<_> = defined
            .iter()
            .take(5)
            .map(|(path, symbol)| format!("{path}:{}", symbol.start))
            .collect();
        let mut text = match defined.len() {
            0 => format!("No definition of `{}` found.", self.name),
            1 => format!("`{}` is defined at {}.", self.name, places[0]),
            n => format!(
                "`{}` has {n} definitions, such as {}. Pass `path` for the uses of one.",
                self.name,
                places.join(", ")
            ),
        };
        text += &missed;
        if sure.is_empty() {
            text += " The code does not say whether these lines use it:";
            return text + &listed(&unsure, HITS) + &around(&unsure);
        }
        text += " Used at:";
        text += &listed(&sure, HITS);
        text += &around(&sure);
        if !unsure.is_empty() {
            text += "\n\nThese may mean something else of that name, or be calls on a value:";
            text += &listed(&unsure, HITS / 2);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ask(files: &[(&str, &str)], name: &str, only: Option<&str>) -> String {
        let crates = calls::Crates::new("shop", files.iter().map(|(path, _)| *path));
        let named = Named::new(&json!({ "name": name })).unwrap();
        let files = files.iter().map(|(path, text)| (*path, Some(*text)));
        named.callers(files, only, &crates, 0)
    }

    #[test]
    fn tells_functions_of_one_name_apart() {
        let files = [
            (
                "a/src/lib.rs",
                "pub mod cart;\npub mod disk;\npub use cart::open;\n",
            ),
            (
                "a/src/cart.rs",
                "pub fn open() {}\nfn again() {\n    // open\n    open();\n    file.open();\n}\n",
            ),
            ("a/src/disk.rs", "pub fn open() {}\n"),
            (
                "a/src/one.rs",
                "use crate::cart::open;\nfn one() {\n    open();\n}\nfn other(x: X) {\n    x.open();\n}\n",
            ),
            ("a/src/two.rs", "fn two() {\n    crate::disk::open();\n}\n"),
            (
                "b/src/lib.rs",
                "use a::open as start;\nfn three() {\n    start();\n}\n",
            ),
        ];
        let found = ask(&files, "open", Some("a/src/cart.rs"));
        let (sure, unsure) = found.split_once("\n\nThese may mean").unwrap();
        assert!(sure.starts_with("`open` is defined at a/src/cart.rs:1."));
        for line in [
            "a/src/cart.rs:4: open();",
            "a/src/one.rs:3: open();",
            "b/src/lib.rs:3: start();",
            "in `one`:",
        ] {
            assert!(sure.contains(line), "{line} {sure}");
        }
        assert!(!sure.contains("two.rs") && !sure.contains(":3: // open"));
        assert!(unsure.contains("two.rs:2: crate::disk::open();"));
        // Rust reaches no function with a dot.
        assert!(!found.contains(": file.open();") && !found.contains(": x.open();"));
        assert!(ask(&files, "open", None).starts_with("`open` has 2 definitions, such as"));
    }

    #[test]
    fn finds_methods_and_scripts() {
        let files = [
            (
                "a/src/cart.rs",
                "impl Cart {\n    pub fn new() {}\n    fn two() {\n        Self::new();\n        Bag::new();\n    }\n}\n",
            ),
            (
                "a/src/lib.rs",
                "mod cart;\nuse cart::Cart;\nfn make() {\n    Cart::new();\n}\n",
            ),
            ("ui/api.ts", "export function load() {}\n"),
            (
                "ui/app.ts",
                "import { load } from './api'\nclass App {\n  run() {\n    load()\n  }\n}\n",
            ),
            (
                "Main.java",
                "class Main {\n  void run() {\n    load();\n  }\n}\n",
            ),
        ];
        let found = ask(&files, "Cart::new", None);
        assert!(
            found.contains("cart.rs:4: Self::new();") && found.contains("lib.rs:4: Cart::new();")
        );
        assert!(!found.contains(":5: Bag::new();") && !found.contains("These may mean"));
        let found = ask(&files, "load", None);
        assert!(found.contains("ui/app.ts:4: load()") && !found.contains("Main.java"));
        // A method is only found by its name.
        let method = [
            (
                "a.rs",
                "impl Cart {\n    fn add(&self) {}\n}\nimpl Bag {\n    fn bag(&self) {\n        self.add();\n    }\n}\n",
            ),
            ("b.rs", "fn b(add: u8, cart: Cart) {\n    cart.add();\n}\n"),
        ];
        let found = ask(&method, "Cart.add", None);
        assert!(found.contains(
            "does not say whether these lines use it:\na.rs:6: self.add();\nb.rs:2: cart.add();"
        ));
        assert!(!found.contains("b.rs:1:") && found.contains("also in 1 place(s)"));
        // Such as one that the pull request removes.
        let found = ask(&files[4..], "load", None);
        assert!(found.starts_with("No definition of `load` found. The code does not say"));
        assert!(found.contains("in `Main.run`:"));
        assert_eq!(ask(&files, "absent", None), "[no use of `absent` found.]");
        assert_eq!(ask(&files[..1], "two", None), "[no use of `two` found.]");
    }
}
