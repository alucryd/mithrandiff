//! Which code of other files a Rust file uses, read from its syntax. A model that lists
//! this misses some and invents others.
use crate::index::{Source, Summary, Symbol};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::{Node, Parser};

/// The source folder of each crate, by the name that code uses.
// shortcut: takes the name of the folder, read Cargo.toml when crates have others.
pub struct Crates(BTreeMap<String, String>);

impl Crates {
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let sources = paths.into_iter().filter(|path| path.ends_with(".rs"));
        let folders: BTreeSet<_> = sources
            .filter_map(|path| Some(path.rsplit_once("/src/")?.0))
            .collect();
        let mut found = BTreeMap::new();
        for folder in folders {
            let name = folder.rsplit('/').next().unwrap_or(folder);
            found
                .entry(name.replace('-', "_"))
                .and_modify(String::clear)
                .or_insert_with(|| format!("{folder}/src"));
        }
        // Two folders with one name say nothing.
        found.retain(|_, folder| !folder.is_empty());
        Self(found)
    }
}

/// Something in a crate, by the crate's source folder and the path in it.
#[derive(Clone, Debug)]
struct Item {
    root: String,
    path: Vec<String>,
}

impl Item {
    /// The module of a file.
    fn module(file: &str) -> Self {
        let file = file.strip_suffix(".rs").unwrap_or(file);
        let (root, rest) = match file.rfind("/src/") {
            Some(at) => file.split_at(at + 4),
            None if file.starts_with("src/") => file.split_at(3),
            None => file.rsplit_once('/').unwrap_or(("", file)),
        };
        let mut path: Vec<String> = rest
            .split('/')
            .filter(|part| !part.is_empty())
            .map(Into::into)
            .collect();
        let last = path.last().map(String::as_str);
        if last == Some("mod") || path.len() == 1 && matches!(last, Some("lib" | "main")) {
            path.pop();
        }
        let root = root.into();
        Self { root, path }
    }

    fn join(&self, path: &[String]) -> Self {
        let mut item = self.clone();
        item.path.extend_from_slice(path);
        item
    }
}

/// The files that can hold a module. Whichever does not exist matches nothing.
fn files(root: &str, module: &[String]) -> [String; 2] {
    let root = if root.is_empty() {
        String::new()
    } else {
        format!("{root}/")
    };
    match module.join("/") {
        path if path.is_empty() => [format!("{root}lib.rs"), format!("{root}main.rs")],
        path => [format!("{root}{path}.rs"), format!("{root}{path}/mod.rs")],
    }
}

fn is_type(name: &str) -> bool {
    name.starts_with(char::is_uppercase)
}

struct Token<'a> {
    kind: &'a str,
    text: &'a str,
}

impl Token<'_> {
    fn is_name(&self) -> bool {
        self.kind.ends_with("identifier") || matches!(self.kind, "crate" | "self" | "super")
    }
}

struct File<'a> {
    source: &'a str,
    crates: &'a Crates,
    /// Modules in files of their own that this one declares.
    children: HashSet<&'a str>,
    imports: HashMap<String, Item>,
    /// Modules from which everything is imported.
    globs: Vec<Item>,
    /// Whether another file can see it, by name.
    defined: BTreeMap<&'a str, bool>,
    symbols: Vec<Symbol>,
    methods: HashSet<&'a str>,
    used: BTreeSet<(String, String, String)>,
}

impl<'a> File<'a> {
    fn text(&self, node: Node) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn name(&self, node: Node) -> Option<&'a str> {
        node.child_by_field_name("name").map(|n| self.text(n))
    }

    /// What a path means in a module, or None if it is not in this repository.
    fn find(&self, path: &[String], module: &Item) -> Option<Item> {
        let (first, rest) = path.split_first()?;
        match first.as_str() {
            "crate" => Some(Item {
                path: rest.to_vec(),
                ..module.clone()
            }),
            "self" => Some(module.join(rest)),
            "super" => {
                let mut parent = module.clone();
                parent.path.pop()?;
                let more = rest.iter().take_while(|part| *part == "super").count();
                for _ in 0..more {
                    parent.path.pop()?;
                }
                Some(parent.join(&rest[more..]))
            }
            name => {
                // First, as a function that is imported can have the name of its module.
                if self.children.contains(name) {
                    return Some(module.join(path));
                }
                if let Some(item) = self.imports.get(name) {
                    return Some(item.join(rest));
                }
                let root = self.crates.0.get(name)?.clone();
                let path = rest.to_vec();
                Some(Item { root, path })
            }
        }
    }

    fn link(&mut self, from: &str, item: &Item) {
        let Some((name, module)) = item.path.split_last() else {
            return;
        };
        for file in files(&item.root, module) {
            self.used.insert((from.into(), file, name.clone()));
        }
    }

    /// Link to a function, or to a type and its function.
    fn uses(&mut self, from: &str, item: &Item) {
        let Some((name, outer)) = item.path.split_last() else {
            return;
        };
        if is_type(name) {
            return;
        }
        let Some((_, module)) = outer.split_last().filter(|(name, _)| is_type(name)) else {
            return self.link(from, item);
        };
        let mut method = Item {
            root: item.root.clone(),
            path: module.to_vec(),
        };
        method.path.push(name.clone());
        self.link(from, &method);
        method.path = outer.to_vec();
        self.link(from, &method);
    }

    /// Read `use a::{b, c as d}`, given the path before it.
    fn import(&mut self, node: Node, before: &[String], module: &Item, public: bool, depth: u8) {
        // Nobody nests them deeper, and each level takes room on the stack.
        if depth > 16 {
            return;
        }
        let words = |text: &str| -> Vec<String> {
            let parts = text.split("::").map(|part| part.trim().to_owned());
            parts.filter(|part| !part.is_empty()).collect()
        };
        let path = |field| match node.child_by_field_name(field) {
            Some(path) => [before, &words(self.text(path))].concat(),
            None => before.to_vec(),
        };
        match node.kind() {
            "use_list" | "scoped_use_list" => {
                let (before, list) = match node.kind() {
                    "use_list" => (before.to_vec(), Some(node)),
                    _ => (path("path"), node.child_by_field_name("list")),
                };
                let Some(list) = list else { return };
                for part in list.named_children(&mut list.walk()) {
                    self.import(part, &before, module, public, depth + 1);
                }
            }
            "use_wildcard" => {
                let text = self.text(node).trim_end_matches('*');
                let path = [before, &words(text)].concat();
                self.globs.extend(self.find(&path, module));
            }
            kind => {
                let mut path = match kind {
                    "use_as_clause" => path("path"),
                    _ => [before, &words(self.text(node))].concat(),
                };
                // `a::{self}` is `a`.
                if path.len() > 1 && path.last().is_some_and(|part| part == "self") {
                    path.pop();
                }
                let alias = node.child_by_field_name("alias").map(|n| self.text(n));
                let name = alias.or(path.last().map(String::as_str));
                let (Some(name), Some(item)) = (name, self.find(&path, module)) else {
                    return;
                };
                let name = name.to_owned();
                // Whoever uses it from here uses what is behind it.
                if public {
                    self.link(&name, &item);
                }
                self.imports.insert(name, item);
            }
        }
    }

    fn define(&mut self, node: Node, kind: &str) {
        let Some(name) = self.name(node) else {
            return;
        };
        let public = kind == "macro" || is_public(node);
        *self.defined.entry(name).or_default() |= public;
        let end = node.child_by_field_name("body").or_else(|| {
            let value = node.child_by_field_name("value");
            value.filter(|_| kind == "constant")
        });
        let end = end.map_or(node.end_byte(), |body| body.start_byte());
        let signature = match kind {
            "macro" => format!("{name}!"),
            _ => {
                let text = self.source[node.start_byte()..end].trim_end();
                let text = text.trim_end_matches(['=', ';', ' ']);
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            }
        };
        self.symbols.push(Symbol {
            name: name.into(),
            kind: kind.into(),
            signature,
            description: String::new(),
        });
    }

    /// Every token in a node, and the names it gives to variables.
    fn tokens(&self, node: Node<'a>) -> (Vec<Token<'a>>, HashSet<&'a str>) {
        let mut tokens = vec![];
        let mut variables = HashSet::new();
        // Not recursive, as code can be nested deeper than the stack allows.
        let mut open = vec![(node, false)];
        while let Some((node, named)) = open.pop() {
            if node.child_count() == 0 {
                let token = Token {
                    kind: node.kind(),
                    text: self.text(node),
                };
                if named && token.is_name() {
                    variables.insert(token.text);
                }
                tokens.push(token);
                continue;
            }
            let pattern = node.child_by_field_name("pattern").map(|n| n.id());
            let all = named || matches!(node.kind(), "match_pattern" | "closure_parameters");
            let at = open.len();
            for child in node.children(&mut node.walk()) {
                open.push((child, all || Some(child.id()) == pattern));
            }
            open[at..].reverse();
        }
        (tokens, variables)
    }

    /// Link what a function or constant uses.
    fn read(&mut self, node: Node<'a>, module: &Item) {
        let Some(from) = self.name(node) else {
            return;
        };
        let (tokens, variables) = self.tokens(node);
        let text = |at: usize| tokens.get(at).map_or("", |token: &Token| token.text);
        let mut at = 0;
        while at < tokens.len() {
            let start = at;
            at += 1;
            if !tokens[start].is_name() {
                continue;
            }
            let before = start.checked_sub(1).map_or("", text);
            if before == "." {
                if matches!(text(at), "(" | "::") {
                    self.methods.insert(tokens[start].text);
                }
                continue;
            }
            let mut path = vec![tokens[start].text.to_owned()];
            while text(at) == "::" && tokens.get(at + 1).is_some_and(Token::is_name) {
                path.push(text(at + 1).into());
                at += 2;
            }
            if before == "'" || before == "::" {
                continue;
            }
            if path.len() > 1 {
                if let Some(item) = self.find(&path, module) {
                    self.uses(from, &item);
                }
                continue;
            }
            let name = tokens[start].text;
            // As in `let now = now()`.
            let called = text(at) == "(";
            if !called && (variables.contains(name) || text(at) == ":") {
                continue;
            }
            if let Some(item) = self.imports.get(name).cloned() {
                self.uses(from, &item);
            } else if called && !variables.contains(name) && !self.defined.contains_key(name) {
                for item in self.globs.clone() {
                    self.uses(from, &item.join(&path));
                }
            }
        }
    }
}

fn is_public(node: Node) -> bool {
    let mut children = node.walk();
    node.children(&mut children)
        .any(|child| child.kind() == "visibility_modifier")
}

/// Take the symbols and links of a Rust file from its code. The summary and the
/// descriptions stay. So do the model's links to methods that are called here, as the
/// syntax does not say where they are. Without valid syntax, everything stays.
pub fn correct(file: &Source, about: &mut Summary, crates: &Crates) {
    if !file.path.ends_with(".rs") {
        return;
    }
    let mut parser = Parser::new();
    let ready = parser.set_language(&tree_sitter_rust::LANGUAGE.into());
    let tree = ready.ok().and_then(|()| parser.parse(&file.content, None));
    let Some(tree) = tree.filter(|tree| !tree.root_node().has_error()) else {
        return;
    };
    let module = Item::module(&file.path);
    let own = files(&module.root, &module.path);
    let mut code = File {
        source: &file.content,
        crates,
        children: HashSet::new(),
        imports: HashMap::new(),
        globs: vec![],
        defined: BTreeMap::new(),
        symbols: vec![],
        methods: HashSet::new(),
        used: BTreeSet::new(),
    };
    let mut imports = vec![];
    let mut bodies = vec![];
    let mut open = vec![(tree.root_node(), module)];
    while let Some((node, module)) = open.pop() {
        let mut test = false;
        for item in node.named_children(&mut node.walk()) {
            let kind = item.kind();
            if kind == "attribute_item" {
                test |= code.text(item).replace(' ', "") == "#[cfg(test)]";
                continue;
            }
            if std::mem::take(&mut test) {
                continue;
            }
            let body = item.child_by_field_name("body");
            match kind {
                "use_declaration" => imports.push((item, module.clone())),
                "mod_item" => {
                    let Some(name) = code.name(item) else {
                        continue;
                    };
                    match body {
                        Some(body) => open.push((body, module.join(&[name.into()]))),
                        None => {
                            code.children.insert(name);
                        }
                    }
                }
                "impl_item" => open.extend(body.map(|body| (body, module.clone()))),
                "function_item" | "const_item" | "static_item" => {
                    let function = kind == "function_item";
                    code.define(item, if function { "function" } else { "constant" });
                    bodies.push((item, module.clone()));
                }
                "struct_item" | "union_item" => code.define(item, "struct"),
                "enum_item" => code.define(item, "enum"),
                "trait_item" => {
                    code.define(item, "trait");
                    open.extend(body.map(|body| (body, module.clone())));
                }
                "type_item" => code.define(item, "type"),
                "macro_definition" => code.define(item, "macro"),
                _ => {}
            }
        }
    }
    for (node, module) in imports {
        if let Some(argument) = node.child_by_field_name("argument") {
            code.import(argument, &[], &module, is_public(node), 0);
        }
    }
    for (node, module) in bodies {
        code.read(node, &module);
    }

    let last = |name: &str| name.rsplit(['.', ':']).next().unwrap_or(name).to_owned();
    let told: BTreeMap<_, _> = std::mem::take(&mut about.symbols)
        .into_iter()
        .map(|symbol| (last(&symbol.name), symbol.description))
        .collect();
    // Files below this one also see what is private.
    let inner = !code.children.is_empty();
    let mut symbols = BTreeMap::new();
    for mut symbol in std::mem::take(&mut code.symbols) {
        let known = told.get(&symbol.name);
        if known.is_some() || inner || code.defined[&*symbol.name] {
            symbol.description = known.cloned().unwrap_or_default();
            symbols.entry(symbol.name.clone()).or_insert(symbol);
        }
    }
    about.symbols = symbols.into_values().collect();
    let kept = std::mem::take(&mut about.calls).into_iter();
    let kept = kept.map(|(from, path, to)| (last(&from), path, last(&to)));
    let kept = kept
        .filter(|(from, _, to)| code.methods.contains(&**to) && code.defined.contains_key(&**from));
    about.calls = kept.collect();
    about.calls.append(&mut code.used);
    about
        .calls
        .retain(|(_, path, _)| *path != file.path && !own.contains(path));
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATHS: [&str; 4] = [
        "app/src/main.rs",
        "my-lib/src/lib.rs",
        "x/a/src/lib.rs",
        "y/a/src/lib.rs",
    ];

    fn read(path: &str, content: &str, mut about: Summary) -> Summary {
        let file = Source {
            path: path.into(),
            content: content.into(),
        };
        correct(&file, &mut about, &Crates::new(PATHS));
        about
    }

    /// Links to files that end with `.rs` in a module of that name.
    fn links(path: &str, content: &str) -> Vec<String> {
        let about = read(path, content, Summary::default());
        let calls = about.calls.into_iter();
        let calls =
            calls.filter(|(_, file, _)| !file.ends_with("/mod.rs") && !file.ends_with("/main.rs"));
        calls
            .map(|(from, file, to)| format!("{from} {file} {to}"))
            .collect()
    }

    #[test]
    fn finds_what_functions_use() {
        let code = r#"
            use crate::{store::{self, failed, now, text as plain}, Shared};
            use child::child;
            use my_lib::index::{hash, Source};
            use std::fmt::write;
            mod child;
            const N: usize = hash(1);
            impl Shared {
                async fn run(&self, text: u8) {
                    let hash = 1;
                    other(hash, text);
                    let now = now();
                    self.go().map_err(failed)?;
                    println!("{}", store::open::<u8>(plain(1)));
                    Source::new(write());
                    super::up::go();
                    child::go(child());
                    Self::own();
                    let Some(Source { path, .. }) = Source::Variant(1) else { return };
                }
            }
            #[cfg(test)]
            mod tests { use super::*; fn t() { crate::no::no(); } }
        "#;
        assert_eq!(
            links("app/src/a/b.rs", code),
            [
                "N my-lib/src/index.rs hash",
                "run app/src/a/b/child.rs child",
                "run app/src/a/b/child.rs go",
                "run app/src/a/up.rs go",
                "run app/src/store.rs failed",
                "run app/src/store.rs now",
                "run app/src/store.rs open",
                "run app/src/store.rs text",
                "run my-lib/src/index.rs Source",
                "run my-lib/src/index.rs new",
            ]
        );
    }

    #[test]
    fn follows_modules() {
        let code = "use super::*; pub use self::deep::Thing; mod deep;
            mod inner { use super::super::x; fn f() { x::go(); super::here(); } }
            fn here() {} fn g() { above(); here(); a::go(); }";
        // From a folder's own file, and with two crates called `a`.
        for path in ["src/m/mod.rs", "src/m.rs"] {
            assert_eq!(
                links(path, code),
                [
                    "Thing src/m/deep.rs Thing",
                    "f src/x.rs go",
                    "g src/lib.rs above"
                ]
            );
        }
        // Nothing is above the crate.
        assert!(links("src/lib.rs", "fn f() { super::super::g(); }").is_empty());
        let both = read("src/m.rs", "fn f() { crate::a::g() }", Summary::default());
        let files = both.calls.iter().map(|(_, file, _)| &**file);
        assert_eq!(files.collect::<Vec<_>>(), ["src/a.rs", "src/a/mod.rs"]);
    }

    #[test]
    fn corrects_the_model() {
        let symbol = |name: &str| Symbol {
            name: name.into(),
            description: format!("Does {name}"),
            ..Symbol::default()
        };
        let call = |from: &str, to: &str| (from.into(), "src/x.rs".into(), to.into());
        let about = Summary {
            summary: "Kept".into(),
            symbols: ["Tool::run", "private", "invented"].map(symbol).into(),
            calls: [
                call("Tool.run", "Store.save"),
                call("run", "load"),
                call("gone", "save"),
            ]
            .into(),
            ..Summary::default()
        };
        let code = "pub(crate) struct Tool;
            impl Tool { pub fn run(&self,
                n: u8) -> u8 { self.store.save() } }
            fn private() {} fn hidden() {} pub const N: u8 = 1;";
        let found = read("src/a.rs", code, about.clone());
        let symbols = found.symbols.iter();
        let symbols: Vec<_> = symbols.map(|s| (&*s.signature, &*s.description)).collect();
        assert_eq!(
            symbols,
            [
                ("pub const N: u8", ""),
                ("pub(crate) struct Tool", ""),
                ("fn private()", "Does private"),
                ("pub fn run(&self, n: u8) -> u8", "Does Tool::run"),
            ]
        );
        assert_eq!(found.calls, [call("run", "save")].into());
        assert_eq!(found.summary, "Kept");
        // Neither broken code nor other languages.
        for (path, code) in [("src/a.rs", "fn {"), ("a.py", "x = 1")] {
            assert_eq!(read(path, code, about.clone()), about);
        }
    }

    #[test]
    fn deep_code_does_not_overflow_the_stack() {
        let deep = format!(
            "fn f() {{ {}1{}; }}",
            "(".repeat(50_000),
            ")".repeat(50_000)
        );
        assert!(links("src/a.rs", &deep).is_empty());
        let deep = format!("use {}a{};", "a::{".repeat(5000), "}".repeat(5000));
        assert!(links("src/a.rs", &deep).is_empty());
    }
}
