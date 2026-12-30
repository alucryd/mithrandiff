//! The same for TypeScript, JavaScript and Python. In all of them, a file says where each
//! name comes from.
use super::{Crates, Found, is_type};
use crate::index::{Source, Symbol};
use std::collections::HashMap;
use tree_sitter::{Node, Parser};

/// Extensions of TypeScript and JavaScript.
pub(super) const SCRIPTS: [&str; 8] = ["ts", "tsx", "js", "jsx", "mts", "mjs", "cts", "cjs"];

/// Something in another file.
#[derive(Clone, Debug)]
struct Import {
    /// Path of a module, usually without its extension.
    module: String,
    /// What it means in the module, or nothing for the module itself.
    names: Vec<String>,
    /// Of a default export, only the name here is known, which is usually the same.
    default: bool,
}

/// What names mean, with None for anything defined here.
type Scope<'a> = HashMap<&'a str, Option<Import>>;

struct File<'a> {
    source: &'a str,
    path: &'a str,
    crates: &'a Crates,
    python: bool,
    /// Those of the file, then those of each function around the code.
    scopes: Vec<Scope<'a>>,
    /// Whether it imports names that it does not list, with `import *`.
    all: bool,
    found: Found,
}

enum Step<'a> {
    Enter(Node<'a>),
    Leave,
}

/// A function or value, with the code that belongs to it.
struct Item<'a> {
    name: &'a str,
    code: Vec<Node<'a>>,
}

fn join(folder: &str, path: &str) -> String {
    match (folder, path) {
        ("", only) | (only, "") => only.into(),
        _ => format!("{folder}/{path}"),
    }
}

/// A path from this folder, or None if it leaves the repository.
fn resolved(folder: &str, path: &str) -> Option<String> {
    let mut parts: Vec<_> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// The folders around a file, the closest first.
fn folders(path: &str) -> impl Iterator<Item = &str> {
    fn up<'a>(path: &&'a str) -> Option<&'a str> {
        (!path.is_empty()).then_some(crate::index::folder(path))
    }
    std::iter::successors(Some(path), up).skip(1)
}

fn children<'a>(node: Node<'a>) -> Vec<Node<'a>> {
    node.named_children(&mut node.walk()).collect()
}

fn is_function(node: Node) -> bool {
    matches!(
        node.kind(),
        "function_definition"
            | "lambda"
            | "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
    )
}

fn is_comprehension(node: Node) -> bool {
    node.kind().ends_with("_comprehension") || node.kind() == "generator_expression"
}

/// The names in a pattern, such as `{a, b: [c]}` or `x, *rest`.
fn names<'a>(pattern: Node<'a>) -> Vec<Node<'a>> {
    let mut found = vec![];
    let mut open = vec![pattern];
    while let Some(node) = open.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => found.push(node),
            "attribute"
            | "subscript"
            | "member_expression"
            | "subscript_expression"
            | "type"
            | "type_annotation" => {}
            "assignment_pattern" | "object_assignment_pattern" => {
                open.extend(node.child_by_field_name("left"));
            }
            "default_parameter" | "typed_default_parameter" => {
                open.extend(node.child_by_field_name("name"));
            }
            "required_parameter" | "optional_parameter" => {
                open.extend(node.child_by_field_name("pattern"));
            }
            _ => open.extend(children(node)),
        }
    }
    found
}

/// Where a definition ends, without its body or value and what introduces them.
fn head(node: Node, inside: &str) -> usize {
    let mut last = node.child_by_field_name(inside);
    while let Some(node) = last {
        last = node.prev_named_sibling();
        if let Some(before) = last.filter(|node| node.kind() != "comment") {
            return before.end_byte();
        }
    }
    node.end_byte()
}

impl<'a> File<'a> {
    fn text(&self, node: Node) -> &'a str {
        &self.source[node.byte_range()]
    }

    fn field(&self, node: Node, name: &str) -> Option<&'a str> {
        node.child_by_field_name(name).map(|node| self.text(node))
    }

    /// The files that can be a module. Whichever does not exist matches nothing.
    fn files(&self, module: &str) -> Vec<String> {
        if self.python {
            let package = join(module, "__init__.py");
            return match module {
                "" => vec![package],
                _ => vec![format!("{module}.py"), package],
            };
        }
        // `./a.js` is `a.ts` before it is compiled.
        let (stem, end) = module.rsplit_once('.').unwrap_or((module, ""));
        let ends: &[&str] = match end {
            "js" => &["js", "ts", "tsx"],
            "jsx" => &["jsx", "tsx"],
            "mjs" => &["mjs", "mts"],
            "cjs" => &["cjs", "cts"],
            _ if SCRIPTS.contains(&end) => return vec![module.into()],
            _ => {
                // Only these can be left out.
                let ends = self.crates.scripts.iter();
                let ends = ends.filter(|end| end.starts_with(['t', 'j']));
                return ends
                    .flat_map(|end| [format!("{module}.{end}"), format!("{module}/index.{end}")])
                    .collect();
            }
        };
        ends.iter().map(|end| format!("{stem}.{end}")).collect()
    }

    fn link(&mut self, from: &str, module: &str, name: &str) {
        for file in self.files(module) {
            self.found.link(from, file, name);
        }
    }

    /// Link to a name, or to a type and its function.
    fn uses(&mut self, from: &str, import: &Import, rest: &[&str]) {
        let names = import.names.iter().map(String::as_str);
        let all: Vec<_> = names.chain(rest.iter().copied()).collect();
        let mut module = import.module.clone();
        // What it uses can have another name, so the model's links to it count.
        if import.default || all.is_empty() {
            let files = self.files(&module).into_iter();
            let files = files.map(|file| (from.to_owned(), file));
            self.found.open.extend(files);
        }
        for (at, name) in all.iter().enumerate().take(8) {
            self.link(from, &module, name);
            if is_type(name) {
                if let Some(next) = all.get(at + 1) {
                    self.link(from, &module, next);
                }
                return;
            }
            // In Python it can also be a module in the package.
            if !self.python {
                return;
            }
            module = join(&module, name);
        }
    }

    /// The path of a module, or None if it is not in this repository.
    fn module(&self, name: &str) -> Option<String> {
        let folder = crate::index::folder(self.path);
        if self.python {
            let rest = name.trim_start_matches('.');
            let path = rest.replace('.', "/");
            if let Some(up) = (name.len() - rest.len()).checked_sub(1) {
                return Some(join(folders(self.path).nth(up)?, &path));
            }
            let first = rest.split('.').next()?;
            let mut bases = folders(self.path).flat_map(|f| [f.to_owned(), join(f, "src")]);
            let base = bases.find(|base| self.crates.modules.contains(&join(base, first)))?;
            return Some(join(&base, &path));
        }
        if name.starts_with('.') {
            let path = resolved(folder, name)?;
            // `..` and `./` are folders, not files of that name.
            let is_folder = matches!(name.rsplit('/').next(), Some("" | "." | ".."));
            return Some(if is_folder {
                join(&path, "index")
            } else {
                path
            });
        }
        // shortcut: the usual alias of the source folder, read tsconfig.json for others.
        let path = name.strip_prefix("@/").or(name.strip_prefix("~/"))?;
        let first = path.split('/').next()?;
        let mut bases = folders(self.path).flat_map(|f| [join(f, "src"), f.to_owned()]);
        let base = bases.find(|base| self.crates.modules.contains(&join(base, first)))?;
        resolved(&base, path)
    }

    /// A module that an import names.
    fn reach(&mut self, name: &str) -> Option<String> {
        let module = self.module(name);
        let module = module.filter(|module| !self.files(module).is_empty());
        match &module {
            Some(module) => self.found.imported.extend(self.files(module)),
            None => {
                let last = name.rsplit(['/', '.']).next().unwrap_or(name);
                self.found.unknown.insert(last.into());
            }
        }
        module
    }

    /// Add a name to a scope. What is not in this repository, as far as this can tell,
    /// leaves the model's links.
    fn bind(&mut self, scope: &mut Scope<'a>, name: &'a str, import: Option<Import>) {
        if import.is_none() {
            self.found.methods.insert(name.into());
        }
        scope.insert(name, import);
    }

    /// Read `import` into a scope.
    fn import(&mut self, node: Node<'a>, scope: &mut Scope<'a>) {
        if self.python {
            return self.python_import(node, scope);
        }
        let Some(source) = node.child_by_field_name("source") else {
            return;
        };
        let module = self.reach(self.text(source).trim_matches(['"', '\'']));
        let import = |names: Vec<String>, default| {
            let module = module.clone()?;
            Some(Import {
                module,
                names,
                default,
            })
        };
        let clause = children(node);
        let clause = clause.iter().find(|node| node.kind() == "import_clause");
        for part in clause.map(|node| children(*node)).unwrap_or_default() {
            match part.kind() {
                "identifier" => {
                    let name = self.text(part);
                    self.bind(scope, name, import(vec![name.into()], true));
                }
                "namespace_import" => {
                    for name in children(part) {
                        self.bind(scope, self.text(name), import(vec![], false));
                    }
                }
                _ => {
                    for one in children(part) {
                        let Some(name) = self.field(one, "name") else {
                            continue;
                        };
                        let alias = self.field(one, "alias").unwrap_or(name);
                        let default = name == "default";
                        let name = if default { alias } else { name };
                        self.bind(scope, alias, import(vec![name.into()], default));
                    }
                }
            }
        }
    }

    fn python_import(&mut self, node: Node<'a>, scope: &mut Scope<'a>) {
        let from = self.field(node, "module_name");
        let module = from.and_then(|from| self.reach(from));
        let mut parts = children(node).into_iter();
        self.all |= parts.any(|part| part.kind() == "wildcard_import");
        for part in node.children_by_field_name("name", &mut node.walk()) {
            let name = self.field(part, "name").unwrap_or(self.text(part));
            let alias = self.field(part, "alias");
            if from.is_some() {
                let import = module.clone().map(|module| Import {
                    module,
                    names: vec![name.into()],
                    default: false,
                });
                if let Some(import) = &import {
                    let inner = self.files(&join(&import.module, name));
                    self.found.imported.extend(inner);
                }
                self.bind(scope, alias.unwrap_or(name), import);
                continue;
            }
            // `import a.b` gives `a`, and `import a.b as c` the module itself.
            let whole = self.reach(name);
            let first = name.split('.').next().unwrap_or(name);
            let (bound, end) = match alias {
                Some(alias) => (alias, ""),
                None => (first, name),
            };
            let import = whole.map(|whole| {
                let end = end.replace('.', "/");
                let base = whole.strip_suffix(&end).unwrap_or(&whole);
                let names = alias.is_none().then(|| first.to_owned());
                Import {
                    module: base.trim_end_matches('/').into(),
                    names: names.into_iter().collect(),
                    default: false,
                }
            });
            self.bind(scope, bound, import);
        }
    }

    /// The names that a function or block defines, or None if it is neither.
    fn scope(&mut self, node: Node<'a>) -> Option<Scope<'a>> {
        let mut scope = Scope::new();
        let mut patterns = vec![];
        if is_function(node) {
            patterns.extend(node.child_by_field_name("parameters"));
            patterns.extend(node.child_by_field_name("parameter"));
        } else if !is_comprehension(node)
            && !matches!(
                node.kind(),
                "statement_block"
                    | "switch_body"
                    | "for_statement"
                    | "for_in_statement"
                    | "catch_clause"
            )
            || self.python && node.kind() == "for_statement"
        {
            return None;
        }
        let mut open = match node.kind() {
            // Names hold for the whole function.
            _ if is_function(node) => node.child_by_field_name("body").into_iter().collect(),
            _ => children(node),
        };
        patterns.extend(node.child_by_field_name("left").filter(|_| !self.python));
        if node.kind() == "function_expression" {
            // Only it sees its own name.
            patterns.extend(node.child_by_field_name("name"));
        }
        if node.kind() == "catch_clause" {
            patterns.extend(node.child_by_field_name("parameter"));
        }
        // Of a function in a script, only `var` holds for all of it.
        let all = is_function(node);
        let mut outer = vec![];
        while let Some(node) = open.pop() {
            match node.kind() {
                kind if all && !self.python && kind != "variable_declaration" => {}
                "import_statement" | "import_from_statement" => {
                    self.import(node, &mut scope);
                    continue;
                }
                "global_statement" | "nonlocal_statement" => outer.extend(names(node)),
                "switch_case" | "switch_default" => open.extend(children(node)),
                "assignment" | "for_statement" | "for_in_clause" => {
                    patterns.extend(node.child_by_field_name("left"));
                }
                "as_pattern_target" => patterns.push(node),
                "lexical_declaration" | "variable_declaration" => {
                    let each = children(node).into_iter();
                    patterns.extend(each.filter_map(|one| one.child_by_field_name("name")));
                }
                "named_expression"
                | "function_definition"
                | "class_definition"
                | "function_declaration"
                | "generator_function_declaration"
                | "class_declaration" => {
                    if let Some(name) = self.field(node, "name") {
                        scope.entry(name).or_insert(None);
                    }
                }
                _ => {}
            }
            let inner = is_function(node) || is_comprehension(node);
            if (self.python || all) && !inner && node.kind() != "class_definition" {
                open.extend(children(node));
            }
        }
        for name in patterns.into_iter().flat_map(names) {
            scope.entry(self.text(name)).or_insert(None);
        }
        for name in outer {
            scope.remove(self.text(name));
        }
        Some(scope)
    }

    /// `a.b.c`, or what it starts with if that is not a name.
    fn chain(&self, mut node: Node<'a>) -> Result<Vec<&'a str>, Node<'a>> {
        let mut parts = vec![];
        while matches!(node.kind(), "attribute" | "member_expression") {
            let name = self.field(node, "attribute");
            parts.extend(name.or_else(|| self.field(node, "property")));
            let Some(object) = node.child_by_field_name("object") else {
                break;
            };
            node = object;
        }
        if node.kind() != "identifier" {
            return Err(node);
        }
        parts.push(self.text(node));
        parts.reverse();
        Ok(parts)
    }

    fn known(&self, name: &str) -> Option<&Import> {
        let scope = self.scopes.iter().rev();
        scope.filter_map(|scope| scope.get(name)).next()?.as_ref()
    }

    fn name_used(&mut self, from: &str, chain: &[&'a str]) {
        if let Some(import) = self.known(chain[0]).cloned() {
            self.uses(from, &import, &chain[1..]);
        } else if self.all
            && !self.found.defined.contains_key(chain[0])
            && !self.scopes.iter().any(|scope| scope.contains_key(chain[0]))
        {
            // The model may know where it is.
            self.found.methods.insert(chain[0].into());
        }
    }

    /// Link what an item uses.
    fn read(&mut self, item: Item<'a>) {
        let from = item.name;
        // Not recursive, as code can be nested deeper than the stack allows.
        let mut open: Vec<_> = item.code.into_iter().map(Step::Enter).collect();
        while let Some(step) = open.pop() {
            let Step::Enter(node) = step else {
                self.scopes.pop();
                continue;
            };
            self.found.line = node.end_position().row + 1;
            match node.kind() {
                "import_statement"
                | "import_from_statement"
                | "type"
                | "global_statement"
                | "nonlocal_statement" => continue,
                "identifier" | "shorthand_property_identifier" => {
                    self.name_used(from, &[self.text(node)]);
                    continue;
                }
                "attribute" | "member_expression" => {
                    match self.chain(node) {
                        Ok(chain) => self.name_used(from, &chain),
                        Err(start) => open.push(Step::Enter(start)),
                    }
                    continue;
                }
                "string_content" | "string" | "string_fragment"
                    if !self.python || node.kind() != "string" =>
                {
                    self.found.query(from, self.text(node));
                    continue;
                }
                "keyword_argument" => {
                    open.extend(node.child_by_field_name("value").map(Step::Enter));
                    continue;
                }
                "call" | "call_expression" => {
                    if let Some(called) = node.child_by_field_name("function") {
                        let name = self.field(called, "attribute");
                        let name = name.or_else(|| self.field(called, "property"));
                        // Such as `tools.max()` after `import * as tools`.
                        let known = self.chain(called).is_ok_and(|chain| {
                            let import = self.known(chain[0]);
                            chain.len() == 2 && import.is_some_and(|i| i.names.is_empty())
                        });
                        self.found
                            .methods
                            .extend(name.filter(|_| !known).map(Into::into));
                        let list = node.child_by_field_name("arguments").map(children);
                        let path = list.and_then(|list| list.first().copied());
                        if let Some(path) = path.filter(|_| called.kind() == "import") {
                            self.reach(self.text(path).trim_matches(['"', '\'']));
                        }
                    }
                }
                _ => {}
            }
            if let Some(scope) = self.scope(node) {
                self.scopes.push(scope);
                // Python reads these before it calls the function.
                let given = node.child_by_field_name("parameters");
                let given = given.filter(|_| self.python).map(children);
                let values = given.into_iter().flatten();
                let values = values.filter_map(|one| one.child_by_field_name("value"));
                open.extend(values.map(Step::Enter));
                open.push(Step::Leave);
            }
            // What it defines is not used.
            let defined = match node.kind() {
                "class_definition" => node.child_by_field_name("name"),
                _ if is_function(node) => node.child_by_field_name("name"),
                "assignment" => node.child_by_field_name("left"),
                _ => None,
            };
            let defined = defined.filter(|name| name.kind() == "identifier");
            let inner = children(node).into_iter();
            let inner = inner.filter(|child| Some(*child) != defined);
            let inner = inner.filter(|child| !child.kind().ends_with("parameters") || !self.python);
            open.extend(inner.map(Step::Enter));
        }
    }

    /// Add a symbol, with the text of its signature.
    fn define(&mut self, name: &str, kind: &str, public: bool, (start, end): (usize, usize)) {
        *self.found.defined.entry(name.into()).or_default() |= public;
        let text = self.source[start..end].trim_end_matches(';');
        self.found.symbols.push(Symbol {
            name: name.into(),
            kind: kind.into(),
            signature: text.split_whitespace().collect::<Vec<_>>().join(" "),
            description: String::new(),
        });
    }

    /// Define the functions of a class, and list its code.
    fn class(
        &mut self,
        name: &'a str,
        node: Node<'a>,
        whole: Node<'a>,
        public: bool,
    ) -> Vec<Item<'a>> {
        let Some(body) = node.child_by_field_name("body") else {
            return vec![];
        };
        self.define(
            name,
            "class",
            public,
            (node.start_byte(), head(node, "body")),
        );
        // Its decorators.
        let outer = children(whole).into_iter();
        let mut own: Vec<_> = outer.filter(|n| whole != node && *n != node).collect();
        let around = children(node).into_iter();
        own.extend(around.filter(|n| *n != body && Some(*n) != node.child_by_field_name("name")));
        let mut items = vec![];
        for member in children(body) {
            let inner = member.child_by_field_name("definition").unwrap_or(member);
            let value = inner.child_by_field_name("value");
            let method = matches!(inner.kind(), "function_definition" | "method_definition");
            let field = self.field(inner, "name");
            let Some(field) = field.filter(|_| method || value.is_some_and(is_function)) else {
                own.push(member);
                continue;
            };
            // Whoever creates one uses the class.
            if field == "constructor" || field.starts_with("__") {
                own.push(member);
                continue;
            }
            let hidden = field.starts_with(['_', '#']) || self.text(inner).starts_with("private ");
            let end = head(value.unwrap_or(inner), "body");
            self.define(
                field,
                "method",
                public && !hidden,
                (inner.start_byte(), end),
            );
            items.push(Item {
                name: field,
                code: vec![member],
            });
        }
        items.push(Item { name, code: own });
        items
    }

    fn python_items(&mut self, root: Node<'a>) -> Vec<Item<'a>> {
        let mut items = vec![];
        let mut imports = Scope::new();
        let mut open = vec![root];
        while let Some(block) = open.pop() {
            for node in children(block) {
                let inner = node.child_by_field_name("definition").unwrap_or(node);
                let name = self
                    .field(inner, "name")
                    .filter(|_| inner.kind().ends_with("_definition"));
                let public = |name: &str| !name.starts_with('_');
                match (inner.kind(), name) {
                    ("import_statement" | "import_from_statement", _) => {
                        self.import(node, &mut imports);
                    }
                    ("function_definition", Some(name)) => {
                        let range = (inner.start_byte(), head(inner, "body"));
                        self.define(name, "function", public(name), range);
                        items.push(Item {
                            name,
                            code: vec![node],
                        });
                    }
                    ("class_definition", Some(name)) => {
                        let found = self.class(name, inner, node, public(name));
                        items.extend(found);
                    }
                    ("expression_statement", _) => {
                        let Some(set) = node.named_child(0).filter(|n| n.kind() == "assignment")
                        else {
                            continue;
                        };
                        let (left, right) = (
                            set.child_by_field_name("left"),
                            set.child_by_field_name("right"),
                        );
                        for name in left.into_iter().flat_map(names) {
                            let end = head(set, "right");
                            let name = self.text(name);
                            // Not in a block, as after `try: import a`.
                            if block == root && imports.contains_key(name) {
                                imports.insert(name, None);
                            }
                            self.define(name, "constant", public(name), (set.start_byte(), end));
                            items.push(Item {
                                name,
                                code: right.into_iter().collect(),
                            });
                        }
                    }
                    // Only runs as a program, so no other file sees it.
                    ("if_statement", _)
                        if self
                            .field(node, "condition")
                            .is_some_and(|text| text.contains("__name__")) => {}
                    // Such as `try: import a`.
                    (kind, _)
                        if kind.ends_with("_statement")
                            || kind.ends_with("_clause")
                            || kind == "block" =>
                    {
                        open.push(node);
                    }
                    _ => {}
                }
            }
        }
        // Whoever imports from a package gets what is behind it.
        if self.path.ends_with("__init__.py") {
            for (name, import) in &imports {
                if let Some(import) = import {
                    self.uses(name, import, &[]);
                }
            }
        }
        self.scopes[0].extend(imports);
        items
    }

    fn script_items(&mut self, root: Node<'a>) -> Vec<Item<'a>> {
        let mut items = vec![];
        let mut imports = Scope::new();
        let mut exported = vec![];
        for node in children(root) {
            let outer = node.kind() == "export_statement";
            let inner = node.child_by_field_name("declaration").unwrap_or(node);
            let inner = match inner.kind() {
                "ambient_declaration" => inner.named_child(0).unwrap_or(inner),
                _ => inner,
            };
            let name = self.field(inner, "name");
            let start = inner.start_byte();
            match (inner.kind(), name) {
                ("import_statement", _) => self.import(node, &mut imports),
                ("export_statement", _) => {
                    let value = node.child_by_field_name("value");
                    exported.extend(value.filter(|n| n.kind() == "identifier").map(|n| {
                        let name = self.text(n);
                        (name, name, None)
                    }));
                    if let Some(code) = value.filter(|n| n.kind() != "identifier") {
                        self.define(
                            "default",
                            "constant",
                            true,
                            (node.start_byte(), code.start_byte()),
                        );
                        items.push(Item {
                            name: "default",
                            code: vec![code],
                        });
                    }
                    let source = node.child_by_field_name("source");
                    let module = source.map(|n| self.reach(self.text(n).trim_matches(['"', '\''])));
                    // shortcut: `export *` names nothing, so links stop at this file.
                    let list = children(node)
                        .into_iter()
                        .filter(|n| n.kind() == "export_clause");
                    for one in list.flat_map(children) {
                        let Some(name) = self.field(one, "name") else {
                            continue;
                        };
                        let alias = self.field(one, "alias").unwrap_or(name);
                        exported.push((name, alias, module.clone()));
                    }
                }
                ("function_declaration" | "generator_function_declaration", Some(name)) => {
                    self.define(name, "function", outer, (start, head(inner, "body")));
                    items.push(Item {
                        name,
                        code: vec![inner],
                    });
                }
                ("function_signature", Some(name)) => {
                    self.define(name, "function", outer, (start, inner.end_byte()));
                }
                ("class_declaration" | "abstract_class_declaration", Some(name)) => {
                    let found = self.class(name, inner, node, outer);
                    items.extend(found);
                }
                ("interface_declaration", Some(name)) => {
                    self.define(name, "interface", outer, (start, head(inner, "body")));
                }
                ("enum_declaration", Some(name)) => {
                    self.define(name, "enum", outer, (start, head(inner, "body")));
                }
                ("type_alias_declaration", Some(name)) => {
                    self.define(name, "type", outer, (start, head(inner, "value")));
                }
                ("lexical_declaration" | "variable_declaration", _) => {
                    for one in children(inner) {
                        let Some(pattern) = one.child_by_field_name("name") else {
                            continue;
                        };
                        let value = one.child_by_field_name("value");
                        let body = value.filter(|value| is_function(*value));
                        let body = body.and_then(|value| value.child_by_field_name("body"));
                        let kind = if body.is_some() {
                            "function"
                        } else {
                            "constant"
                        };
                        let end = match value.filter(|_| body.is_some()) {
                            Some(function) => head(function, "body"),
                            None => head(one, "value"),
                        };
                        // With `const` before the first one.
                        let first = one.prev_named_sibling().is_none();
                        let start = if first { start } else { one.start_byte() };
                        for name in names(pattern) {
                            let name = self.text(name);
                            self.define(name, kind, outer, (start, end));
                            items.push(Item {
                                name,
                                code: value.into_iter().collect(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        for (name, alias, module) in exported {
            let default = module.is_some() && name == "default";
            if default {
                self.found.defined.entry(alias.into()).or_insert(true);
            }
            let import = match module {
                Some(module) => module.map(|module| Import {
                    module,
                    names: vec![if default { alias } else { name }.into()],
                    default,
                }),
                None => imports.get(name).cloned().flatten(),
            };
            match import {
                Some(import) => self.uses(alias, &import, &[]),
                None => {
                    if let Some(public) = self.found.defined.get_mut(name) {
                        *public = true;
                    }
                }
            }
        }
        self.scopes[0].extend(imports);
        items
    }
}

/// None if the syntax is not valid, or if this cannot tell what it imports.
pub(super) fn find(file: &Source, crates: &Crates) -> Option<Found> {
    let end = file.path.rsplit_once('.')?.1;
    let python = end == "py";
    let language = match end {
        "py" => tree_sitter_python::LANGUAGE,
        // Here `<a>b` is a cast.
        "ts" | "mts" | "cts" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        _ => tree_sitter_typescript::LANGUAGE_TSX,
    };
    // shortcut: these keep the model's links, read them when a repository needs it.
    if !python && (file.content.contains("require(") || file.content.contains("module.exports")) {
        return None;
    }
    let mut parser = Parser::new();
    parser.set_language(&language.into()).ok()?;
    let tree = parser.parse(&file.content, None)?;
    let root = tree.root_node();
    if root.has_error() {
        return None;
    }
    let mut code = File {
        source: &file.content,
        path: &file.path,
        crates,
        python,
        scopes: vec![Scope::new()],
        all: false,
        found: Found::default(),
    };
    let items = if python {
        code.python_items(root)
    } else {
        code.script_items(root)
    };
    for item in items {
        // Pytest passes an imported fixture as the parameter of that name.
        let function = item
            .code
            .first()
            .map(|n| n.child_by_field_name("definition").unwrap_or(*n));
        let given = function.filter(|_| python && item.name.starts_with("test"));
        let given = given.and_then(|node| node.child_by_field_name("parameters"));
        for name in given.into_iter().flat_map(names) {
            code.found.line = name.start_position().row + 1;
            code.name_used(item.name, &[code.text(name)]);
        }
        code.read(item);
    }
    Some(code.found)
}
