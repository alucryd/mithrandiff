//! Which code of other files a Rust file uses, read from its syntax. A model that lists
//! this misses some and invents others.
use crate::index::{Source, Summary, Symbol};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use tree_sitter::{Node, Parser};

/// The source folder of each crate, by the name that code uses.
// shortcut: takes the name of the folder, read Cargo.toml when crates have others.
pub struct Crates(BTreeMap<String, String>);

impl Crates {
    /// A crate that is the whole repository has its name.
    pub fn new<'a>(repo: &str, paths: impl IntoIterator<Item = &'a str>) -> Self {
        let sources = paths.into_iter().filter(|path| path.ends_with(".rs"));
        let folders: BTreeSet<_> = sources
            .filter_map(|path| match path.rsplit_once("/src/") {
                Some((folder, _)) => Some(folder),
                None => path.starts_with("src/").then_some(""),
            })
            .collect();
        let mut found = BTreeMap::new();
        for folder in folders {
            let place = if folder.is_empty() { repo } else { folder };
            let name = place.rsplit('/').next().unwrap_or(place);
            let source = format!("{folder}/src");
            let source = source.trim_start_matches('/');
            found
                .entry(name.replace('-', "_"))
                .and_modify(String::clear)
                .or_insert_with(|| source.to_owned());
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
    /// Reached by the name of its crate, so it starts at `lib.rs`.
    library: bool,
}

/// Splits a file without its extension into the source folder of its crate and the path in
/// it, which is empty for a file that is a crate of its own.
fn split(file: &str) -> (&str, &str) {
    let after = |folder: &str| {
        let inside = file.rfind(&format!("/{folder}/")).map(|at| at + 1);
        let at = inside.or_else(|| file.starts_with(&format!("{folder}/")).then_some(0));
        at.map(|at| at + folder.len())
    };
    if let Some(end) = after("src/bin") {
        // `src/bin/tool.rs`, or a folder with a `main.rs`.
        return match file[end + 1..].find('/') {
            Some(folder) => file.split_at(end + 1 + folder),
            None => (&file[..end], ""),
        };
    }
    if let Some(end) = after("src") {
        return file.split_at(end);
    }
    let Some(end) = ["tests", "benches", "examples"].into_iter().find_map(after) else {
        return file.rsplit_once('/').unwrap_or(("", file));
    };
    match file[end + 1..].strip_suffix("/main") {
        Some(folder) => (&file[..end + 1 + folder.len()], ""),
        None if file[end + 1..].contains('/') => file.split_at(end),
        None => (&file[..end], ""),
    }
}

impl Item {
    /// The module of a file.
    fn module(file: &str) -> Self {
        let file = file.strip_suffix(".rs").unwrap_or(file);
        let (root, rest) = split(file);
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
        Self {
            root,
            path,
            library: false,
        }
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
    /// Where this file's own module can be.
    own: [String; 2],
    crates: &'a Crates,
    /// Modules in files of their own that this one declares.
    children: HashSet<&'a str>,
    imports: HashMap<String, Item>,
    /// Modules from which everything is imported.
    globs: Vec<Item>,
    /// Functions that a plain name can mean here.
    functions: HashSet<&'a str>,
    /// Whether another file can see it, by name.
    defined: BTreeMap<&'a str, bool>,
    symbols: Vec<Symbol>,
    methods: HashSet<&'a str>,
    used: BTreeSet<(String, String, String)>,
}

impl<'a> File<'a> {
    fn text(&self, node: Node) -> &'a str {
        let text = &self.source[node.byte_range()];
        text.strip_prefix("r#").unwrap_or(text)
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
                Some(Item {
                    root,
                    path: rest.to_vec(),
                    library: true,
                })
            }
        }
    }

    fn link(&mut self, from: &str, item: &Item) {
        let Some((name, module)) = item.path.split_last() else {
            return;
        };
        for file in files(&item.root, module) {
            let wrong = if item.library {
                module.is_empty() && file.ends_with("main.rs")
            } else {
                self.own.contains(&file)
            };
            if wrong {
                continue;
            }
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
            path: module.to_vec(),
            ..item.clone()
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
            let parts = text
                .split("::")
                .map(|part| part.trim().trim_start_matches("r#").to_owned());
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
        let public = kind == "macro" || self.is_public(node);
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

    /// The imports in a function. Those hold for the whole file here, which is enough.
    fn inside(&mut self, function: Node<'a>) -> Vec<Node<'a>> {
        let mut found = vec![];
        let mut open = vec![function];
        while let Some(node) = open.pop() {
            match node.kind() {
                "use_declaration" => found.push(node),
                "function_item" => self.functions.extend(self.name(node)),
                _ => {}
            }
            open.extend(node.named_children(&mut node.walk()));
        }
        found
    }

    fn is_public(&self, node: Node) -> bool {
        node.children(&mut node.walk())
            .any(|child| child.kind() == "visibility_modifier" && self.text(child) != "pub(self)")
    }

    /// Files that an import can mean.
    fn imported(&self) -> BTreeSet<String> {
        let mut found: BTreeSet<_> = self.used.iter().map(|(_, file, _)| file.clone()).collect();
        for item in self.imports.values().chain(&self.globs) {
            found.extend(files(&item.root, &item.path));
            // A function or type is in the module before it, and a variant in the one before that.
            for outer in item.path.len().saturating_sub(2)..item.path.len() {
                found.extend(files(&item.root, &item.path[..outer]));
            }
        }
        found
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
            // Already read as an import.
            if node.kind() == "use_declaration" {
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
            // After `a::<T>`, and not at the start of `::a`.
            let later = before == "::" && start > 1 && text(start - 2) == ">";
            if matches!(before, "'" | "fn") || later {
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
            // Not macros, as those of the language would link to every such module.
            let called = text(at) == "(" || text(at) == "::" && text(at + 1) == "<";
            if !called && (variables.contains(name) || text(at) == ":") {
                continue;
            }
            if let Some(item) = self.imports.get(name).cloned() {
                self.uses(from, &item);
            } else if called && !variables.contains(name) && !self.functions.contains(name) {
                for item in self.globs.clone() {
                    self.uses(from, &item.join(&path));
                }
            }
        }
    }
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
    let mut code = File {
        source: &file.content,
        own: files(&module.root, &module.path),
        crates,
        children: HashSet::new(),
        imports: HashMap::new(),
        globs: vec![],
        functions: HashSet::new(),
        defined: BTreeMap::new(),
        symbols: vec![],
        methods: HashSet::new(),
        used: BTreeSet::new(),
    };
    let mut imports = vec![];
    // Those of the file come last, so they win.
    let mut local = vec![];
    let mut bodies = vec![];
    let mut open = vec![(tree.root_node(), module)];
    while let Some((node, module)) = open.pop() {
        let mut test = false;
        let methods = node.kind() == "declaration_list"
            && node.parent().is_some_and(|n| n.kind() != "mod_item");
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
                    if function && !methods {
                        code.functions.extend(code.name(item));
                    }
                    let uses = body.map(|body| code.inside(body)).unwrap_or_default();
                    local.extend(uses.into_iter().map(|item| (item, module.clone())));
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
    for (node, module) in local.into_iter().chain(imports) {
        if let Some(argument) = node.child_by_field_name("argument") {
            code.import(argument, &[], &module, code.is_public(node), 0);
        }
    }
    for (node, module) in bodies {
        code.read(node, &module);
    }

    let last = |name: &str| {
        let name = name.rsplit(['.', ':']).next().unwrap_or(name);
        name.trim_start_matches("r#").to_owned()
    };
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
    // The model knows which of the files it can be exists, but also invents some.
    let imported = code.imported();
    about.imports.retain(|path| imported.contains(path));
    about.calls.append(&mut code.used);
    about.calls.retain(|(_, path, _)| *path != file.path);
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATHS: [&str; 5] = [
        "src/lib.rs",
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
        correct(&file, &mut about, &Crates::new("me/whole", PATHS));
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
    fn knows_where_crates_start() {
        let code = "mod help; fn f() { help::go(); crate::other::go(); whole::cart::add(); }";
        for (path, folder) in [
            ("tests/f.rs", "tests"),
            ("tests/f/main.rs", "tests/f"),
            ("src/bin/f.rs", "src/bin"),
            ("a/src/bin/f/main.rs", "a/src/bin/f"),
            ("src/tests/mod.rs", "src"),
        ] {
            let inner = if path == "src/tests/mod.rs" {
                "/tests"
            } else {
                ""
            };
            let mut found = links(path, code);
            found.sort();
            let mut expected = [
                format!("f {folder}{inner}/help.rs go"),
                format!("f {folder}/other.rs go"),
                "f src/cart.rs add".into(),
            ];
            expected.sort();
            assert_eq!(found, expected, "{path}");
        }
        // The program of a library uses it by its name.
        let about = read(
            "my-lib/src/main.rs",
            "fn main() { my_lib::run(); crate::own(); }",
            Summary::default(),
        );
        let lib = ("main".into(), "my-lib/src/lib.rs".into(), "run".into());
        assert_eq!(about.calls, [lib].into());
    }

    #[test]
    fn follows_imports_everywhere() {
        let code = "use crate::glob::*; mod r#type;
            impl S { fn far(&self) {} }
            fn f() {
                use crate::a::{b, c as d};
                fn near() {}
                d(); far(); wide::<u8>(); near(); r#type::go(); ::my_lib::go(); Thing::<u8>::b();
            }";
        assert_eq!(
            links("src/m.rs", code),
            [
                "f my-lib/src/lib.rs go",
                "f src/a.rs c",
                "f src/glob.rs far",
                "f src/glob.rs wide",
                "f src/m/type.rs go",
            ]
        );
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
            imports: ["src/x.rs", "src/y/mod.rs", "src/invented.rs"]
                .map(Into::into)
                .into(),
            symbols: ["Tool::run", "private", "invented"].map(symbol).into(),
            calls: [
                call("Tool.run", "Store.save"),
                call("run", "load"),
                call("gone", "save"),
            ]
            .into(),
            ..Summary::default()
        };
        let code = "use crate::{x::Store, y}; pub(crate) struct Tool;
            impl Tool { pub fn run(&self,
                n: u8) -> u8 { self.store.save() } }
            fn private() {} pub(self) fn hidden() {} pub const N: u8 = 1;";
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
        let real = ["src/x.rs", "src/y/mod.rs"].map(String::from);
        assert_eq!(found.imports, real.into());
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
