//! Which code of other files a file uses, read from its syntax. A model that lists this
//! misses some and invents others.
mod scripts;
mod tables;

use crate::index::{Source, Summary, Symbol, folder};
use scripts::SCRIPTS;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
pub use tables::changed as changed_tables;
use tree_sitter::{Node, Parser};

/// Where the crates of a repository are.
pub struct Crates {
    /// The source folder of each library, by the name that code uses.
    // shortcut: takes the name of the folder, read Cargo.toml when crates have others.
    libraries: BTreeMap<String, String>,
    /// Folders with a `main.rs`, other than source folders.
    programs: HashSet<String>,
    /// Python and TypeScript files without their extension, and the folders with some.
    modules: HashSet<String>,
    /// Extensions of the TypeScript and JavaScript files.
    scripts: BTreeSet<&'static str>,
}

impl Crates {
    /// A crate that is the whole repository has its name.
    pub fn new<'a>(repo: &str, paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut found = BTreeMap::new();
        let mut programs = HashSet::new();
        let mut modules = HashSet::new();
        let mut scripts = BTreeSet::new();
        for path in paths {
            let (stem, end) = path.rsplit_once('.').unwrap_or((path, ""));
            let script = SCRIPTS.into_iter().find(|known| *known == end);
            scripts.extend(script);
            if script.is_some() || end == "py" {
                let mut place = stem;
                while !place.is_empty() && modules.insert(place.to_owned()) {
                    place = folder(place);
                }
            }
            let Some((source, file)) = path.rsplit_once('/') else {
                continue;
            };
            let crate_folder = match source {
                "src" => Some(repo),
                _ => source.strip_suffix("/src"),
            };
            match (file, crate_folder) {
                ("main.rs", None) => {
                    programs.insert(source.to_owned());
                }
                ("lib.rs", Some(folder)) => {
                    let name = folder.rsplit('/').next().unwrap_or(folder);
                    let folders: &mut BTreeSet<_> =
                        found.entry(name.replace('-', "_")).or_default();
                    folders.insert(source.to_owned());
                }
                _ => {}
            }
        }
        // Two folders with one name say nothing.
        found.retain(|_, folders| folders.len() == 1);
        let libraries = found
            .into_iter()
            .filter_map(|(name, folders)| Some((name, folders.into_iter().next()?)))
            .collect();
        Self {
            libraries,
            programs,
            modules,
            scripts,
        }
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
fn split<'a>(file: &'a str, crates: &Crates) -> (&'a str, &'a str) {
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
    match file[end + 1..].find('/').map(|folder| end + 1 + folder) {
        Some(folder) if crates.programs.contains(&file[..folder]) => file.split_at(folder),
        Some(_) => file.split_at(end),
        None => (&file[..end], ""),
    }
}

impl Item {
    /// The module of a file.
    fn module(file: &str, crates: &Crates) -> Self {
        let file = file.strip_suffix(".rs").unwrap_or(file);
        let (root, rest) = split(file, crates);
        let mut path: Vec<String> = rest
            .split('/')
            .filter(|part| !part.is_empty())
            .map(Into::into)
            .collect();
        let start = match path.last().map(String::as_str) {
            Some("mod") => true,
            Some("main") => path.len() == 1,
            // Next to the `main.rs` of a program it is a module like any other.
            Some("lib") => path.len() == 1 && !crates.programs.contains(root),
            _ => false,
        };
        if start {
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
    /// Whether it compares, for `<` and `>`.
    compares: bool,
    line: usize,
}

impl Token<'_> {
    fn is_name(&self) -> bool {
        self.kind.ends_with("identifier") || matches!(self.kind, "crate" | "self" | "super")
    }
}

/// What the code of a file says.
#[derive(Default)]
struct Found {
    symbols: Vec<Symbol>,
    /// Whether another file can see it, by name.
    defined: HashMap<String, bool>,
    /// Whether files below this one also see what is private.
    inner: bool,
    /// What it uses from an unknown place. Here the model's links count.
    methods: HashSet<String>,
    /// With the line of each use, or 0 for one that only passes it on.
    used: BTreeSet<(String, String, String, usize)>,
    /// The line that is read, from 1, or 0 for what is not in a function or constant.
    line: usize,
    /// Files that an import can mean.
    imported: BTreeSet<String>,
    /// Who uses something of a file under a name that it may not have.
    open: BTreeSet<(String, String)>,
    /// Last part of the imports from an unknown place.
    unknown: HashSet<String>,
}

impl Found {
    fn link(&mut self, from: &str, file: String, name: &str) {
        self.used
            .insert((from.into(), file, name.into(), self.line));
    }

    /// Link to the tables in a string.
    fn query(&mut self, from: &str, text: &str) {
        let tables = tables::queried(text).into_iter();
        self.used
            .extend(tables.map(|name| (from.into(), tables::TABLE.into(), name, self.line)));
    }
}

struct File<'a> {
    source: &'a str,
    /// Where this file's own module can be.
    own: [String; 2],
    crates: &'a Crates,
    /// Modules in files of their own that this one declares.
    children: HashSet<Vec<String>>,
    imports: HashMap<String, Item>,
    /// Modules from which everything is imported.
    globs: Vec<Item>,
    /// What a plain name can mean here without an import.
    local: HashSet<&'a str>,
    found: Found,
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
            // `::a`, which is always a crate.
            "" => self.library(rest),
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
                let child = module.join(&path[..1]);
                if self.children.contains(&child.path) {
                    return Some(child.join(rest));
                }
                if let Some(item) = self.imports.get(name) {
                    return Some(item.join(rest));
                }
                self.library(path)
            }
        }
    }

    fn library(&self, path: &[String]) -> Option<Item> {
        let (name, rest) = path.split_first()?;
        Some(Item {
            root: self.crates.libraries.get(name)?.clone(),
            path: rest.to_vec(),
            library: true,
        })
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
            self.found.link(from, file, name);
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
            let parts = text.trim_end_matches("::").split("::");
            let parts = parts.map(|part| part.trim().trim_start_matches("r#").to_owned());
            parts.collect()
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
                let path = match self.text(node).trim_end_matches('*').trim_end() {
                    "" => before.to_vec(),
                    text => [before, &words(text)].concat(),
                };
                if let Some(item) = self.find(&path, module) {
                    self.reach(&item);
                    self.globs.push(item);
                }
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
                    self.found.line = 0;
                    self.link(&name, &item);
                }
                self.reach(&item);
                self.imports.insert(name, item);
            }
        }
    }

    fn reach(&mut self, item: &Item) {
        self.found.imported.extend(files(&item.root, &item.path));
        // A function or type is in the module before it, and a variant in the one before that.
        for outer in item.path.len().saturating_sub(2)..item.path.len() {
            self.found
                .imported
                .extend(files(&item.root, &item.path[..outer]));
        }
    }

    fn define(&mut self, node: Node, kind: &str) {
        let Some(name) = self.name(node) else {
            return;
        };
        // What is in a trait is as public as the trait.
        let holder = node.parent().and_then(|list| list.parent());
        let holder = holder.filter(|holder| holder.kind() == "trait_item");
        let public = kind == "macro" || self.is_public(holder.unwrap_or(node));
        *self.found.defined.entry(name.into()).or_default() |= public;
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
        self.found.symbols.push(Symbol {
            name: name.into(),
            kind: kind.into(),
            signature,
            description: String::new(),
        });
    }

    /// Link what a function or constant uses, with the imports and functions inside it.
    fn body(&mut self, node: Node<'a>, module: &Item) {
        let mut uses = vec![];
        let mut inner = vec![];
        let code = ["body", "value"].map(|field| node.child_by_field_name(field));
        let mut open: Vec<_> = code.into_iter().flatten().collect();
        while let Some(node) = open.pop() {
            match node.kind() {
                "use_declaration" => uses.push(node),
                "function_item" => inner.extend(self.name(node)),
                _ => {}
            }
            open.extend(node.named_children(&mut node.walk()));
        }
        if uses.is_empty() && inner.is_empty() {
            return self.read(node, module);
        }
        let outside = (self.imports.clone(), self.globs.clone(), self.local.clone());
        for name in &inner {
            self.imports.remove(*name);
        }
        self.local.extend(inner);
        for node in uses {
            self.import_all(node, module);
        }
        self.read(node, module);
        (self.imports, self.globs, self.local) = outside;
    }

    fn import_all(&mut self, node: Node, module: &Item) {
        if let Some(argument) = node.child_by_field_name("argument") {
            self.import(argument, &[], module, self.is_public(node), 0);
        }
    }

    fn is_public(&self, node: Node) -> bool {
        node.children(&mut node.walk())
            .any(|child| child.kind() == "visibility_modifier" && self.text(child) != "pub(self)")
    }

    /// Every token in a node, and the names it gives to variables.
    fn tokens(&self, node: Node<'a>) -> (Vec<Token<'a>>, HashSet<&'a str>) {
        let mut tokens = vec![];
        let mut variables = HashSet::new();
        // Not recursive, as code can be nested deeper than the stack allows.
        let mut open = vec![(node, false, false)];
        while let Some((node, named, compares)) = open.pop() {
            // Escapes would split a string.
            if node.child_count() == 0 || node.kind() == "string_literal" {
                let token = Token {
                    kind: node.kind(),
                    text: self.text(node),
                    compares,
                    line: node.end_position().row + 1,
                };
                if named && matches!(token.kind, "identifier" | "shorthand_field_identifier") {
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
            // The `if` after a pattern.
            let guard = node.child_by_field_name("condition").map(|n| n.id());
            let all = match node.kind() {
                "match_pattern" | "closure_parameters" => true,
                "scoped_identifier" | "scoped_type_identifier" => false,
                _ => named,
            };
            let compares = node.kind() == "binary_expression";
            let at = open.len();
            for child in node.children(&mut node.walk()) {
                let id = Some(child.id());
                open.push((child, all && id != guard || id == pattern, compares));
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
            self.found.line = tokens[start].line;
            if matches!(tokens[start].kind, "string_literal" | "string_content") {
                self.found.query(from, tokens[start].text);
            }
            if !tokens[start].is_name() {
                continue;
            }
            let before = start.checked_sub(1).map_or("", text);
            if before == "." {
                if matches!(text(at), "(" | "::") {
                    self.found.methods.insert(tokens[start].text.into());
                }
                continue;
            }
            let mut path = vec![tokens[start].text.to_owned()];
            let mut next = at;
            while text(next) == "::" {
                if tokens.get(next + 1).is_some_and(Token::is_name) {
                    path.push(text(next + 1).into());
                    // What is in `<>` is read on its own.
                    if at == next {
                        at += 2;
                    }
                    next += 2;
                } else if let Some(end) = generics(&tokens, next + 1) {
                    next = end;
                } else {
                    break;
                }
            }
            self.found.line = tokens[at - 1].line;
            let absolute = before == "::";
            // The rest of `a::<T>::b`, which was read with its start.
            let later =
                absolute && start > 1 && text(start - 2) == ">" && !tokens[start - 2].compares;
            if matches!(before, "'" | "fn") {
                continue;
            }
            // Of a type that can be anywhere, as in `<T as Trait>::new()`.
            if later || path[0] == "Self" {
                self.found.methods.insert(tokens[at - 1].text.into());
                continue;
            }
            if absolute {
                path.insert(0, String::new());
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
            } else if called && !variables.contains(name) && !self.local.contains(name) {
                for item in self.globs.clone() {
                    self.uses(from, &item.join(&path));
                }
            }
        }
    }
}

/// What is in a module of a file.
#[derive(Default)]
struct Module<'a> {
    imports: Vec<Node<'a>>,
    bodies: Vec<Node<'a>>,
    local: HashSet<&'a str>,
}

/// What follows the `<...>` that starts here.
fn generics(tokens: &[Token], start: usize) -> Option<usize> {
    let mut depth = 0;
    // Nobody writes longer ones, and in a macro the `<` can be anything.
    for (at, token) in tokens.iter().enumerate().skip(start).take(100) {
        match token.text {
            "<" if !token.compares => depth += 1,
            ">" if !token.compares => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (at > start).then_some(at + 1);
        }
    }
    None
}

/// None if the syntax is not valid.
fn rust(file: &Source, crates: &Crates) -> Option<Found> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_rust::LANGUAGE.into())
        .ok()?;
    let tree = parser.parse(&file.content, None)?;
    if tree.root_node().has_error() {
        return None;
    }
    let module = Item::module(&file.path, crates);
    let mut code = File {
        source: &file.content,
        own: files(&module.root, &module.path),
        crates,
        children: HashSet::new(),
        imports: HashMap::new(),
        globs: vec![],
        local: HashSet::new(),
        found: Found::default(),
    };
    let mut modules: BTreeMap<_, Module> = BTreeMap::new();
    let mut open = vec![(tree.root_node(), module.clone())];
    while let Some((node, module)) = open.pop() {
        let here = modules.entry(module.path.clone()).or_default();
        let mut test = false;
        let methods = node
            .parent()
            .is_some_and(|n| matches!(n.kind(), "impl_item" | "trait_item"));
        for item in node.named_children(&mut node.walk()) {
            let kind = item.kind();
            if kind == "attribute_item" {
                test |= code.text(item).replace(' ', "") == "#[cfg(test)]";
                continue;
            }
            // It can stand between the attribute and its item.
            if matches!(kind, "line_comment" | "block_comment") {
                continue;
            }
            if std::mem::take(&mut test) {
                continue;
            }
            let body = item.child_by_field_name("body");
            if !methods && !matches!(kind, "mod_item" | "macro_definition") {
                here.local.extend(code.name(item));
            }
            match kind {
                "use_declaration" => here.imports.push(item),
                "mod_item" => {
                    let Some(name) = code.name(item) else {
                        continue;
                    };
                    let child = module.join(&[name.into()]);
                    match body {
                        Some(body) => open.push((body, child)),
                        None => {
                            code.children.insert(child.path);
                        }
                    }
                }
                "impl_item" | "foreign_mod_item" => {
                    open.extend(body.map(|body| (body, module.clone())))
                }
                "function_item" | "const_item" | "static_item" => {
                    let function = kind == "function_item";
                    code.define(item, if function { "function" } else { "constant" });
                    here.bodies.push(item);
                }
                "function_signature_item" => code.define(item, "function"),
                "struct_item" | "union_item" => code.define(item, "struct"),
                "enum_item" => code.define(item, "enum"),
                "trait_item" => {
                    code.define(item, "trait");
                    open.extend(body.map(|body| (body, module.clone())));
                }
                "type_item" | "associated_type" => code.define(item, "type"),
                "macro_definition" => code.define(item, "macro"),
                _ => {}
            }
        }
    }
    let mut outer = BTreeMap::new();
    // Each one after the module that it is in.
    for (path, here) in modules {
        let module = Item {
            path,
            ..module.clone()
        };
        (code.imports, code.globs, code.local) = Default::default();
        for node in here.imports {
            code.import_all(node, &module);
        }
        code.local = here.local;
        // As with `use super::*`.
        let all = code.globs.iter().filter(|item| item.root == module.root);
        let all: Vec<_> = all
            .filter_map(|item| outer.get(&item.path).cloned())
            .collect();
        for (imports, globs, local) in all {
            for (name, item) in imports {
                code.imports.entry(name).or_insert(item);
            }
            code.globs.extend(globs);
            code.local.extend(local);
        }
        for node in here.bodies {
            code.body(node, &module);
        }
        let names = (code.imports.clone(), code.globs.clone(), code.local.clone());
        outer.insert(module.path, names);
    }

    code.found.inner = !code.children.is_empty();
    Some(code.found)
}

/// None for other languages, or without valid syntax.
fn read(file: &Source, crates: &Crates) -> Option<Found> {
    match file.path.rsplit_once('.').map_or("", |(_, end)| end) {
        "rs" => rust(file, crates),
        end if end == "py" || SCRIPTS.contains(&end) => scripts::find(file, crates),
        _ => None,
    }
}

/// What uses something of another file, that file, what it uses there, and the line of the
/// use or 0 if it only passes it on. Not every file exists, as code can mean one of several.
pub fn places(file: &Source, crates: &Crates) -> Vec<(String, String, String, usize)> {
    let used = read(file, crates).map(|found| found.used);
    used.into_iter().flatten().collect()
}

/// Take the symbols and links of a file from its code. The summary and the descriptions
/// stay. So do the model's links to methods that are called here, as the syntax does not
/// say where they are. For other languages, or without valid syntax, everything stays.
pub fn correct(file: &Source, about: &mut Summary, crates: &Crates) {
    let Some(mut found) = read(file, crates) else {
        return;
    };
    let last = |name: &str| {
        let name = name.rsplit(['.', ':']).next().unwrap_or(name);
        name.trim_start_matches("r#").to_owned()
    };
    let told: BTreeMap<_, _> = std::mem::take(&mut about.symbols)
        .into_iter()
        .map(|symbol| (last(&symbol.name), symbol.description))
        .collect();
    let mut symbols = BTreeMap::new();
    for mut symbol in std::mem::take(&mut found.symbols) {
        let known = told.get(&symbol.name);
        if known.is_some() || found.inner || found.defined[&symbol.name] {
            symbol.description = known.cloned().unwrap_or_default();
            symbols.entry(symbol.name.clone()).or_insert(symbol);
        }
    }
    about.symbols = symbols.into_values().collect();
    let kept = std::mem::take(&mut about.calls).into_iter();
    let kept = kept.map(|(from, path, to)| (last(&from), path, last(&to)));
    let kept = kept.filter(|(from, path, to)| {
        found.defined.contains_key(from)
            && (found.methods.contains(to) || found.open.contains(&(from.clone(), path.clone())))
    });
    about.calls = kept.collect();
    // The model knows which of the files it can be exists, but also invents some.
    about.imports.retain(|path| {
        let mut parts = path.split(['/', '.']);
        found.imported.contains(path) || parts.any(|part| found.unknown.contains(part))
    });
    let used = found.used.into_iter();
    about
        .calls
        .extend(used.map(|(from, path, to, _)| (from, path, to)));
    about.calls.retain(|(_, path, _)| *path != file.path);
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATHS: [&str; 10] = [
        "src/lib.rs",
        "app/src/main.rs",
        "my-lib/src/lib.rs",
        "x/a/src/lib.rs",
        "y/a/src/lib.rs",
        "my-lib/src/deep/src/mod.rs",
        "my-lib/src/main.rs",
        "tests/f/main.rs",
        "tests/f/lib.rs",
        "src/bin/f/main.rs",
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
                    sqlx::query!("SELECT 1 FROM roms");
                    sqlx::query("select 1 \
                        from\n \"games\"");
                    sqlx::query(r"select 1 from raw");
                    Source::new(write());
                    super::up::go();
                    child::go(child());
                    Self::own();
                    let Some(Source { path, .. }) = Source::Variant(1) else { return };
                }
            }
            #[cfg(test)]
            // A comment.
            /* Another. */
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
                "run table: games",
                "run table: raw",
                "run table: roms",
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
            ("tests/common/mod.rs", "tests"),
            ("src/bin/f.rs", "src/bin"),
            ("a/src/bin/f/main.rs", "a/src/bin/f"),
            ("src/tests/mod.rs", "src"),
        ] {
            let inner = match path {
                "src/tests/mod.rs" => "/tests",
                "tests/common/mod.rs" => "/common",
                _ => "",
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
        // Files next to the `main.rs` of a program are its modules.
        for folder in ["tests/f", "src/bin/f"] {
            for file in ["lib", "help"] {
                let path = format!("{folder}/{file}.rs");
                let about = read(&path, "fn f() { super::root(); }", Summary::default());
                let main = ("f".into(), format!("{folder}/main.rs"), "root".into());
                assert!(about.calls.contains(&main), "{path}");
            }
        }
        assert!(links("src/m.rs", "fn f() { deep::go(); }").is_empty());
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
    fn knows_the_line_of_each_use() {
        let file = Source {
            path: "src/m.rs".into(),
            content: "pub use crate::a::b;\nfn f() {\n    b();\n    \"SELECT 1 FROM carts\";\n}\n"
                .into(),
        };
        let found = places(&file, &Crates::new("whole", ["src/a.rs"]));
        let lines = |name: &str| -> BTreeSet<_> {
            let own = found.iter().filter(|(_, _, to, _)| to == name);
            own.map(|(from, _, _, line)| (&**from, *line)).collect()
        };
        assert_eq!(lines("b"), [("b", 0), ("f", 3)].into());
        assert_eq!(lines("carts"), [("f", 4)].into());
    }

    #[test]
    fn keeps_names_apart() {
        let code = "use crate::file::foo; use crate::glob::*; use crate::a::Thing; mod my_lib;
            fn one() { use crate::x::foo; foo(); }
            fn two() { use crate::y::{foo, other::*}; foo(); }
            fn three() { foo(); fn near() {} near(); }
            fn four() { near(); tuple(); foreign(); fn foo() {} foo(); }
            fn five() { Thing::<Vec<u8>>::new(); let _ = 1 > ::my_lib::go(); my_lib::go(); }
            struct tuple(); extern \"C\" { fn foreign(); }";
        assert_eq!(
            links("src/m.rs", code),
            [
                "five my-lib/src/lib.rs go",
                "five src/a.rs Thing",
                "five src/a.rs new",
                "five src/m/my_lib.rs go",
                "four src/glob.rs near",
                "one src/x.rs foo",
                "three src/file.rs foo",
                "two src/y.rs foo",
            ]
        );
        // An import of a crate, whatever modules there are.
        let code = "mod my_lib; use ::my_lib::go; fn f() { go(); }";
        assert_eq!(links("src/m.rs", code), ["f my-lib/src/lib.rs go"]);
    }

    #[test]
    fn keeps_modules_apart() {
        let code = "use crate::x::foo; use crate::glob::*; mod child; fn here() {}
            mod a { use crate::y::foo; fn a() { foo(); child::go(); } }
            mod b { fn b() { foo(); } }
            mod c { use super::*; fn c() { foo(); child(); here(); } }
            const N: u8 = { use crate::z::n; n() };
            fn d(e: E) { match e { E::wide if near() => wide(), _ => {} } }";
        assert_eq!(
            links("src/m.rs", code),
            [
                "N src/z.rs n",
                "a src/y.rs foo",
                "c src/glob.rs child",
                "c src/x.rs foo",
                "d src/glob.rs near",
                "d src/glob.rs wide",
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
            imports: ["src/x.rs", "src/y/mod.rs", "src/called.rs"]
                .map(Into::into)
                .into(),
            symbols: ["Tool::run", "private", "invented"].map(symbol).into(),
            calls: [
                call("Tool.run", "Store.save"),
                call("run", "load"),
                call("run", "make"),
                call("run", "new"),
                call("gone", "save"),
            ]
            .into(),
            ..Summary::default()
        };
        let code = "use crate::{x::Store, y}; pub(crate) struct Tool;
            impl Tool { pub fn run(&self,
                n: u8) -> u8 { self.store.save(); crate::called::go();
                Self::make(); <u8 as New>::new() } }
            pub trait Open { fn must(); } trait Shut { fn never(); }
            fn private() {} pub(self) fn hidden() {} pub const N: u8 = 1;";
        let found = read("src/a.rs", code, about.clone());
        let symbols = found.symbols.iter();
        let symbols: Vec<_> = symbols.map(|s| (&*s.signature, &*s.description)).collect();
        assert_eq!(
            symbols,
            [
                ("pub const N: u8", ""),
                ("pub trait Open", ""),
                ("pub(crate) struct Tool", ""),
                ("fn must()", ""),
                ("fn private()", "Does private"),
                ("pub fn run(&self, n: u8) -> u8", "Does Tool::run"),
            ]
        );
        for name in ["save", "make", "new"] {
            assert!(found.calls.contains(&call("run", name)), "{name}");
        }
        assert!(!found.calls.contains(&call("run", "load")));
        assert_eq!(found.summary, "Kept");
        let real = ["src/x.rs", "src/y/mod.rs"].map(String::from);
        assert_eq!(found.imports, real.into());
        // Neither broken code nor other languages.
        for (path, code) in [("src/a.rs", "fn {"), ("a.rb", "x = 1")] {
            assert_eq!(read(path, code, about.clone()), about);
        }
    }

    fn script(path: &str, content: &str) -> Summary {
        let paths = [
            "ui/src/app.tsx",
            "ui/src/lib/api.ts",
            "ui/old.js",
            "pkg/shop/cart.py",
            "pkg/shop/__init__.py",
            "src/tool/run.py",
        ];
        let file = Source {
            path: path.into(),
            content: content.into(),
        };
        let mut about = Summary {
            symbols: vec![Symbol {
                name: "invented".into(),
                ..Symbol::default()
            }],
            imports: [
                "ui/src/lib/api.ts",
                "packages/kit/index.ts",
                "ui/invented.ts",
            ]
            .map(Into::into)
            .into(),
            calls: ["save", "kit", "wrong"]
                .map(|to| ("App".into(), "x.ts".into(), to.into()))
                .into(),
            ..Summary::default()
        };
        correct(&file, &mut about, &Crates::new("me/whole", paths));
        about
    }

    /// Links to one of the files that a module can be.
    fn short(about: &Summary, end: &str) -> Vec<String> {
        let calls = about.calls.iter();
        let calls = calls.filter(|(_, file, _)| {
            file.ends_with(end) && !file.contains("index.") && !file.contains("__init__")
        });
        calls
            .map(|(from, file, to)| format!("{from} {file} {to}"))
            .collect()
    }

    #[test]
    fn reads_typescript() {
        let code = r#"
            import Page, { api as client, Kind, type Row } from "@/lib/api"
            import * as tools from "../tools/list.js"
            import { kit } from "@acme/kit"
            export { deep as shallow } from "./deep"
            export * from "./rest"
            const LIMIT: number = tools.max(1), other = 2
            export default function App({ rows, one = 1 }: { rows: Row[] }) {
                const Page = 1
                rows.map((client) => client.save(kit))
                { const tools = 1; tools.no() }
                sql`DELETE FROM carts WHERE id = ${one}`
                sql('select 1\nfrom items')
                return <Kind.Box a={{ client, tools: 1 }} b={Page}>{Kind.make()}</Kind.Box>
            }
            export const load = async (id: string): Promise<Row> => tools.find(id)
            export class Store extends Kind {
                private hidden = () => 1
                constructor() { tools.start() }
                run(at: number): void { client.go() }
            }
            interface Shape { a: Row }
            export { LIMIT }"#;
        let about = script("ui/src/pages/app.tsx", code);
        assert_eq!(
            short(&about, ".ts"),
            [
                "App ui/src/lib/api.ts Box",
                "App ui/src/lib/api.ts Kind",
                "App ui/src/lib/api.ts api",
                "App ui/src/lib/api.ts make",
                "App x.ts kit",
                "App x.ts save",
                "LIMIT ui/src/tools/list.ts max",
                "Store ui/src/lib/api.ts Kind",
                "Store ui/src/tools/list.ts start",
                "load ui/src/tools/list.ts find",
                "run ui/src/lib/api.ts api",
                "shallow ui/src/pages/deep.ts deep",
            ]
        );
        let signatures: Vec<_> = about.symbols.iter().map(|s| &*s.signature).collect();
        assert_eq!(
            signatures,
            [
                "function App({ rows, one = 1 }: { rows: Row[] })",
                "const LIMIT: number",
                "class Store extends Kind",
                "const load = async (id: string): Promise<Row>",
                "run(at: number): void",
            ]
        );
        assert_eq!(
            short(&about, "table:"),
            ["App table: carts", "App table: items"]
        );
        // One from here, and one that can be a package of this repository.
        let real = ["packages/kit/index.ts", "ui/src/lib/api.ts"].map(String::from);
        assert_eq!(about.imports, real.into());
        let code = r#"
            import wrong, { value, max } from "./x"
            import * as save from "./tools"
            import { a } from "@/lib/../../out"
            import { b } from "@/lib/../../../../out"
            export /* é */ default () => { a(b); save.save(); }
            function App() { { var value = 1 } value(); wrong() }
            function pick(x) { switch (x) { case 1: const max = 1; return max } }"#;
        let about = script("ui/src/x/a.ts", code);
        assert_eq!(
            short(&about, ".ts"),
            [
                "App ui/src/x/x.ts wrong",
                "default ui/out.ts a",
                "default ui/src/x/tools.ts save",
            ]
        );
        // What the model says of a default import stays.
        let mut about = Summary {
            calls: ["f", "g", "h"]
                .map(|from| (from.into(), "ui/x.ts".into(), "Page".into()))
                .into(),
            ..Summary::default()
        };
        let file = Source {
            path: "ui/a.ts".into(),
            content: "import render, * as all from './x'
                function f() { render() }
                function g() { all.save() }
                function h() { all[1]() }"
                .into(),
        };
        correct(&file, &mut about, &Crates::new("me/whole", ["ui/a.ts"]));
        assert_eq!(
            short(&about, "ui/x.ts"),
            [
                "f ui/x.ts Page",
                "f ui/x.ts render",
                "g ui/x.ts save",
                "h ui/x.ts Page"
            ]
        );
        // A folder is its index.
        for (path, from, index) in [
            ("a.ts", "./", "index.ts"),
            ("ui/a.ts", "..", "index.ts"),
            ("ui/a.ts", ".", "ui/index.ts"),
        ] {
            let code = format!("import {{ b }} from '{from}'\nexport const c = b");
            let about = script(path, &code);
            let files: Vec<_> = about.calls.iter().map(|(_, file, _)| &**file).collect();
            assert!(files.contains(&index), "{files:?}");
            assert!(!files.contains(&"ui.ts") && !files.contains(&".ts"));
        }
        // Neither the name of a function here, nor the model's link to a default export.
        let mut about = Summary {
            calls: [("shown".into(), "ui/x.ts".into(), "Page".into())].into(),
            ..Summary::default()
        };
        let file = Source {
            path: "ui/a.ts".into(),
            content: "import { run } from './x'
                export { default as shown } from './x'
                export const other = function run() { run() }
                class C { run() {} }"
                .into(),
        };
        correct(&file, &mut about, &Crates::new("me/whole", ["ui/a.ts"]));
        assert_eq!(
            short(&about, "ui/x.ts"),
            ["shown ui/x.ts Page", "shown ui/x.ts shown"]
        );
        // A name of a loop only counts in it.
        let code = "import { i } from './x'
            function f() { for (let i = 0; i < 1; i++) {} i() }";
        assert_eq!(short(&script("ui/a.ts", code), "ui/x.ts"), ["f ui/x.ts i"]);
        // Without a file that it can mean, it is unknown.
        let mut about = Summary {
            imports: ["ui/x.mjs".into()].into(),
            ..Summary::default()
        };
        correct(&file, &mut about, &Crates::new("me/whole", ["ui/x.mjs"]));
        assert_eq!(about.imports.len(), 1);
        // Not read, so nothing changes.
        for code in ["const a = require('./a')", "function {"] {
            assert_eq!(script("ui/a.js", code).calls.len(), 3);
        }
    }

    #[test]
    fn reads_python() {
        let code = r#"
import json, shop.cart
import tool.run as runner
from . import near
from ..up import (fixture, Thing as Other)
from shop import cart, total
try:
    from .fast import quick
except ImportError:
    quick = None
LIMIT: int = cart.limit(1)
_hidden = 1

@near.wrap
def test_all(fixture, total, *rest) -> int:  # A comment
    from .late import late
    late(quick, key=total, near=1)
    late("SELECT 1 FROM\n items")
    json.dumps(shop.cart.add(1))
    [runner for runner in rest]
    return Other.make(f"{runner.go()}")

class Shop(Other):
    size = total
    def __init__(self):
        near.start()
    async def run(self, at=1): return self.save(late)

if __name__ == "__main__":
    args = 1
"#;
        let about = script("pkg/tests/test_a.py", code);
        assert_eq!(
            short(&about, ".py"),
            [
                // A name can be in a package, or a module of it.
                "LIMIT pkg/shop.py cart",
                "LIMIT pkg/shop/cart.py limit",
                "Shop pkg/shop.py total",
                "Shop pkg/tests.py near",
                "Shop pkg/tests/near.py start",
                "Shop pkg/up.py Thing",
                "test_all pkg.py shop",
                "test_all pkg/shop.py cart",
                "test_all pkg/shop.py total",
                "test_all pkg/shop/cart.py add",
                "test_all pkg/tests.py near",
                "test_all pkg/tests/fast.py quick",
                "test_all pkg/tests/late.py late",
                "test_all pkg/tests/near.py wrap",
                "test_all pkg/up.py Thing",
                "test_all pkg/up.py fixture",
                "test_all pkg/up.py make",
                "test_all src/tool/run.py go",
            ]
        );
        let signatures: Vec<_> = about.symbols.iter().map(|s| &*s.signature).collect();
        assert_eq!(
            signatures,
            [
                "LIMIT: int",
                "class Shop(Other)",
                "quick",
                "async def run(self, at=1)",
                "def test_all(fixture, total, *rest) -> int",
            ]
        );
        assert_eq!(short(&about, "table:"), ["test_all table: items"]);
        // A package passes on what it imports.
        let about = script("pkg/shop/__init__.py", "from .cart import add as plus");
        assert_eq!(short(&about, ".py"), ["plus pkg/shop/cart.py add"]);

        let code = r#"
from .a import value, other, late
from .c import size
size = 1
def f(x=value):
    from .b import value
    return value
def g():
    global other
    other(size)
    other = 1
match 1:
    case 1:
        def h(): late()
def i(x=lambda late: 1): return late
def j():
    global value
    value = 1
class K(Base):
    def k(self): return late
"#;
        assert_eq!(
            short(&script("pkg/x.py", code), ".py"),
            [
                "f pkg/a.py value",
                "f pkg/b.py value",
                "g pkg/a.py other",
                "h pkg/a.py late",
                "i pkg/a.py late",
                "k pkg/a.py late",
            ]
        );
        let all = script("pkg/__init__.py", "from .a import *");
        assert!(all.calls.is_empty(), "{:?}", all.calls);
        let code = "from .a import *\nkit = 1\ndef App(): return kit\n";
        assert!(script("pkg/x.py", code).calls.is_empty());
        // With `import *`, only the model may know where a name is.
        let code = "from .a import *\nfrom .b import wrong\ndef App(save): kit(save, wrong)\n";
        assert_eq!(
            short(&script("pkg/x.py", code), "s"),
            ["App x.ts kit"],
            "{code}"
        );
    }

    #[test]
    fn deep_code_does_not_overflow_the_stack() {
        let deep = format!(
            "fn f() {{ {}1{}; }}",
            "(".repeat(50_000),
            ")".repeat(50_000)
        );
        assert!(links("src/a.rs", &deep).is_empty());
        let deep = format!("f({}1{})", "(".repeat(50_000), ")".repeat(50_000));
        for path in ["a.py", "a.ts"] {
            script(path, &format!("x = lambda: {deep}"));
            script(path, &format!("const x = () => {deep}"));
            script(path, &format!("x = (1){}", ".b".repeat(50_000)));
        }
        let deep = format!("use {}a{};", "a::{".repeat(5000), "}".repeat(5000));
        assert!(links("src/a.rs", &deep).is_empty());
    }
}
