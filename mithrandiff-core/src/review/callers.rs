//! Who uses a function or type, from the code of the reviewed commit. The index only knows
//! the default branch.
use super::{
    prompt::language,
    symbols::{Symbol, code_only, symbols},
    tools::{HITS, Named, around, listed},
};
use crate::{calls, index::Source};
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

/// Whether the name after this is in a comment, for languages without a parser here.
fn is_comment(before: &str) -> bool {
    let line = before.trim_start();
    ["//", "/*", "* ", "# ", "<!--"]
        .iter()
        .any(|start| line.starts_with(start))
        || line.contains(" // ")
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
    let owner = &before[before.trim_end_matches(is_word).len()..];
    (!owner.is_empty()).then_some(owner)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Where the whole name is in the text. Not `\b`, as scripts have `$` in names.
fn mentions<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    text.match_indices(name).map(|(at, _)| at).filter(|at| {
        !text[..*at].ends_with(is_word) && !text[at + name.len()..].starts_with(is_word)
    })
}

/// The names of what this file only passes on, out of the names in others.
fn passed_on<'a>(
    file: &'a File,
    reached: &BTreeSet<(String, String)>,
) -> impl Iterator<Item = (String, String)> + 'a {
    let uses = file.uses.iter().filter(|(from, path, to, line)| {
        let own = |symbol: &Symbol| symbol.owner.is_empty() && symbol.name == from;
        *line == 0 && from != "_" && is_reached(reached, path, to) && !file.symbols.iter().any(own)
    });
    let names: Vec<_> = uses
        .map(|(from, ..)| (file.path.to_owned(), from.clone()))
        .collect();
    names.into_iter()
}

fn is_reached(reached: &BTreeSet<(String, String)>, path: &str, name: &str) -> bool {
    reached.iter().any(|(a, b)| a == path && b == name)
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
        let mut unread = vec![];
        for (path, content) in files {
            let Some(content) = content else {
                left_out += usize::from(!language(path).is_empty());
                continue;
            };
            unread.push((path, content));
        }
        let mut take = |name: &str| -> Vec<File> {
            let found = unread.extract_if(.., |(_, content)| mentions(content, name).any(|_| true));
            let read = |(path, content): (&'a str, &'a str)| {
                let source = Source {
                    path: path.into(),
                    content: content.into(),
                };
                File {
                    path,
                    content,
                    symbols: symbols(content, language(path)),
                    uses: calls::places(&source, crates),
                }
            };
            found.map(read).collect()
        };
        let known = take(name);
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
        if name.starts_with(char::is_uppercase) {
            defined.dedup_by_key(|(path, symbol)| (*path, symbol.owner));
        }
        let own: BTreeSet<_> = defined.iter().map(|(path, _)| *path).collect();
        // The files through which others reach it, with its name or that of its type there.
        let outer = if of.is_empty() { name } else { of };
        let mut reached: BTreeSet<(String, String)> = own
            .iter()
            .map(|path| (path.to_string(), outer.to_owned()))
            .collect();
        // Files that only know it by another name.
        let mut more: Vec<File> = vec![];
        let mut names = BTreeSet::from([name.to_owned()]);
        loop {
            for (_, name) in &reached {
                if names.insert(name.clone()) {
                    more.extend(take(name));
                }
            }
            let before = reached.len();
            let files = known.iter().chain(&more);
            let passed: Vec<_> = files.flat_map(|file| passed_on(file, &reached)).collect();
            reached.extend(passed);
            if reached.len() == before {
                break;
            }
        }

        let families: BTreeSet<_> = own.iter().map(|path| family(path)).collect();
        let types: BTreeSet<_> = defined.iter().map(|(_, symbol)| symbol.owner).collect();

        let (mut sure, mut unsure): (Places, Places) = Default::default();
        let mut dropped = 0;
        for file in known.iter().chain(&more) {
            let lines = |wanted: &dyn Fn(&str, &str) -> bool| -> BTreeSet<usize> {
                let uses = file.uses.iter();
                let uses = uses.filter(|(_, path, to, line)| *line > 0 && wanted(path, to));
                uses.map(|(_, _, _, line)| *line).collect()
            };
            let mut certain = lines(&|path, to| is_reached(&reached, path, to));
            // `Cart::add` also names the type, which tells it from others in that file.
            if !of.is_empty() {
                let method =
                    |path: &str, to: &str| to == name && reached.iter().any(|r| r.0 == path);
                certain = &certain & &lines(&method);
            }
            let mut others = BTreeSet::new();
            let mut definitions = BTreeSet::new();
            let code = code_only(file.content, language(file.path));
            let code: Vec<_> = code.split('\n').collect();
            let has_comments = !matches!(family(file.path), "rust" | "typescript" | "python");
            for (i, line) in code.iter().enumerate() {
                let at = i + 1;
                for start in mentions(line, name) {
                    let holds = |s: &&Symbol| s.start <= at && at <= s.end;
                    let mut around = file.symbols.iter().filter(holds);
                    let inner = file.symbols.iter().rfind(holds);
                    // The first one in a definition is its name.
                    let named = around.rfind(|s| s.name == name);
                    if named.is_some_and(|s| definitions.insert(s.start))
                        || has_comments && is_comment(&line[..start])
                        || inner.is_none() && is_import(line)
                    {
                        continue;
                    }
                    let before = &line[..start];
                    let owner = owner(before);
                    // Of another type.
                    let is_other = owner.is_some_and(|owner| {
                        owner.starts_with(char::is_uppercase)
                            && owner != "Self"
                            && !types.contains(owner)
                    });
                    // Any other lowercase name without a call is a variable or field.
                    let rest = &line[start + name.len()..];
                    let is_method = before.ends_with(['.', ':']);
                    let is_call = ["(", "::<", "<", "!("].iter().any(|c| rest.starts_with(c))
                        && if types.contains("") {
                            // A function of Rust is not reached with a dot.
                            types.len() > 1 || !file.path.ends_with(".rs") || !before.ends_with('.')
                        } else {
                            is_method
                        };
                    let can_be = is_call || name.starts_with(char::is_uppercase);
                    let is_own = own.contains(file.path)
                        && !before.ends_with(['"', '\'', '`'])
                        && match owner {
                            Some("") => types.contains("") && can_be,
                            // Not in another type of this file.
                            Some("Self" | "self" | "this") => inner.is_some_and(|s| {
                                let own = if s.owner.is_empty() { s.name } else { s.owner };
                                types.contains(own)
                                        // A function inside has a `this` of its own.
                                        && !code[s.start - 1..at]
                                            .iter()
                                            .any(|line| mentions(line, "function").next().is_some())
                            }),
                            Some(owner) => owner == of,
                            None => false,
                        };
                    // Here it can also be a value, as in `each(open)`.
                    let can_be = can_be
                        || owner == Some("") && types.contains("") && own.contains(file.path);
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
    fn follows_other_names() {
        let files = [
            (
                "a/src/lib.rs",
                "mod cart;\npub use cart::open as start;\npub use cart::Cart as Bag;\n",
            ),
            (
                "a/src/cart.rs",
                "pub fn open() {}\npub struct Cart;\nimpl Cart {\n    pub fn new() {}\n}\n",
            ),
            ("b/src/lib.rs", "pub use a::start as go;\n"),
            (
                "c/src/lib.rs",
                "use b::go;\nfn c() {\n    go();\n    a::Bag::new();\n}\n",
            ),
            (
                "d/src/lib.rs",
                "fn d() {\n    a::start();\n    a::other();\n}\n",
            ),
            (
                "ui/a.ts",
                "export function $load() {}\nexport function load() { $load() }\n",
            ),
            ("ui/b.ts", "export { $load as get } from './a'\n"),
            (
                "ui/c.ts",
                "import { get } from './b'\nexport const c = () => get()\n",
            ),
        ];
        let found = ask(&files, "open", None);
        assert!(
            found.contains("c/src/lib.rs:3: go();")
                && found.contains("d/src/lib.rs:2: a::start();")
        );
        assert!(!found.contains(":3: a::other();"));
        assert!(ask(&files, "Cart::new", None).contains("c/src/lib.rs:4: a::Bag::new();"));
        let found = ask(&files, "$load", None);
        assert!(found.contains("ui/a.ts:2:") && found.contains("ui/c.ts:2:"));
        assert_eq!(ask(&files, "load", None), "[no use of `load` found.]");
    }

    #[test]
    fn leaves_out_what_is_not_code() {
        let files = [
            (
                "a.rs",
                "fn open() {}\nfn a() {\n    let open = \"open()\"; // open()\n    b(); // open()\n    each(open);\n}\n",
            ),
            ("b.rs", "fn b() {} // open()\n"),
            ("c.py", "def open(): pass\ndef c(): return 6 // open()\n"),
            (
                "D.java",
                "class D {\n  void d() {\n    e(); // open()\n  }\n}\n",
            ),
        ];
        let found = ask(&files[..2], "open", None);
        assert!(!found.contains("Used at") && !found.contains("b.rs"));
        assert!(
            found.contains("a.rs:3:") && found.contains("a.rs:5:") && !found.contains("a.rs:4:")
        );
        assert!(ask(&files[2..3], "open", None).contains("Used at:\nc.py:2:"));
        assert_eq!(ask(&files[3..], "open", None), "[no use of `open` found.]");
        // Neither an object with such a function, nor what `this` is in a function.
        let method = [(
            "a.ts",
            "function open() {}\nconst a = {\n  open() {},\n}\nclass Cart {\n  add() {}\n  two() {\n    const f = function () {\n      this.add()\n    }\n  }\n}\n",
        )];
        let found = ask(&method, "open", Some("a.ts"));
        assert!(
            !found.contains("Used at") && !found.contains("a.ts:3: "),
            "{found}"
        );
        assert!(!ask(&method, "Cart.add", None).contains("Used at"));
        // `this` is not where a function is.
        let method = [(
            "a.ts",
            "function open() {}\nfunction a(this: A) {\n  this.open()\n}\n",
        )];
        assert!(!ask(&method, "open", None).contains("Used at"));
        // A method of a script, and two of one type.
        let files = [
            (
                "cart.ts",
                "export class Cart {\n  add() {}\n  two() {\n    this.add()\n  }\n}\n",
            ),
            (
                "cart.rs",
                "impl A for Cart {\n    fn a() {}\n}\nimpl B for Cart {\n    fn a() {}\n}\nfn c() {\n    Cart::a();\n}\n",
            ),
        ];
        let found = ask(&files, "Cart.add", None);
        assert!(found.starts_with("`Cart.add` is defined at cart.ts:2. Used at:\ncart.ts:4:"));
        assert!(ask(&files, "Cart.a", None).starts_with("`Cart.a` has 2 definitions"));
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
