//! Finds functions and types in source code, by common patterns.
use super::packages::regex;
use regex::Regex;
use serde::Serialize;
use std::{collections::HashMap, sync::LazyLock};
use tree_sitter::{Node, Parser};

#[derive(Debug, PartialEq, Serialize)]
pub struct Symbol<'a> {
    pub name: &'a str,
    /// The type a method belongs to, or empty.
    pub owner: &'a str,
    /// First and last line, from 1.
    pub start: usize,
    pub end: usize,
}

impl Symbol<'_> {
    /// Whether this is what a plain name or `Type.method` refers to.
    pub fn is(&self, name: &str) -> bool {
        match name.rsplit_once('.') {
            Some((owner, method)) => self.owner == owner && self.name == method,
            None => self.name == name,
        }
    }
}

/// Where a symbol starts, and whether to look for others inside.
type Patterns = Vec<(Regex, bool)>;

fn patterns(sources: &[(&str, bool)]) -> Patterns {
    let compile = |(source, inside): &(&str, bool)| (regex(source), *inside);
    sources.iter().map(compile).collect()
}

static PYTHON: LazyLock<Patterns> = LazyLock::new(|| {
    patterns(&[
        (r"^(?<indent>\s*)(?:async\s+)?def\s+(?<name>\w+)", false),
        (r"^(?<indent>\s*)class\s+(?<name>\w+)", true),
    ])
});
static GO: LazyLock<Patterns> = LazyLock::new(|| {
    patterns(&[
        (
            r"^func\s+(?:\(\s*\w+\s+\*?(?<owner>\w+)(?:\[[^\]]*\])?\s*\)\s+)?(?<name>\w+)\s*\(",
            false,
        ),
        (r"^type\s+(?<name>\w+)\s+(?:struct|interface)\s*\{", false),
    ])
});
/// For code in macros, which the parser leaves alone.
static RUST: LazyLock<Patterns> = LazyLock::new(|| {
    patterns(&[
        (r"^\s*impl(?:<[^>]*>)?\s+(?<name>\w+)", true),
        (
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|trait)\s+(?<name>\w+)",
            false,
        ),
        (
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:(?:const|async|unsafe)\s+)*fn\s+(?<name>\w+)",
            false,
        ),
    ])
});
static JAVA: LazyLock<Patterns> = LazyLock::new(|| {
    patterns(&[
        (
            r"^\s*(?:(?:public|private|protected|static|abstract|final|sealed|non-sealed|strictfp)\s+)*(?:class|interface|enum|record)\s+(?<name>\w+)",
            true,
        ),
        (
            r"^\s*(?:public|private|protected)?\s*(?:static\s+)?(?:final\s+)?(?:synchronized\s+)?(?:\w+(?:<[^>]*>)?(?:\[\])*\s+)(?<name>\w+)\s*\(",
            false,
        ),
    ])
});
/// Also for other languages with braces.
static SCRIPT: LazyLock<Patterns> = LazyLock::new(|| {
    patterns(&[
        (
            r"^\s*(?:export\s+)?(?:default\s+)?class\s+(?<name>\w+)",
            false,
        ),
        (
            r"^\s*(?:export\s+)?(?:async\s+)?function\s+(?<name>\w+)",
            false,
        ),
        (
            r"^\s*(?:export\s+)?(?:const|let|var)\s+(?<name>\w+)\s*=\s*(?:async\s+)?(?:\([^)]*\)|[^=])\s*=>",
            false,
        ),
    ])
});

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The line after an indented block.
fn block_end(lines: &[&str], start: usize, indent: usize) -> usize {
    let ends = |line: &&str| {
        // The end of a parameter list over several lines is not the end.
        !line.trim().is_empty() && indentation(line) <= indent && !line.trim().starts_with(')')
    };
    let rest = &lines[start + 1..];
    start + 1 + rest.iter().position(ends).unwrap_or(rest.len())
}

/// The line after the brace that closes the first one.
fn brace_end(lines: &[&str], start: usize) -> usize {
    if lines[start].contains(';') && !lines[start].contains('{') {
        return start + 1; // Only a declaration.
    }
    let mut depth = 0;
    // The braces of parameters, as in `function Page({ id }) {`, are not the body.
    let mut parentheses = 0;
    for (at, line) in lines.iter().enumerate().skip(start) {
        for c in line.chars() {
            match c {
                '(' if depth == 0 => parentheses += 1,
                ')' if depth == 0 => parentheses -= 1,
                '{' | '}' if parentheses > 0 => {}
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return at + 1;
                    }
                }
                _ => {}
            }
        }
    }
    lines.len()
}

/// A function or type of Rust.
struct Item<'a> {
    name: &'a str,
    /// The line after it.
    end: usize,
    /// Whether to look for others inside.
    inside: bool,
}

/// The functions and types of Rust code outside macros, by their first line.
fn items(source: &str) -> HashMap<usize, Item<'_>> {
    let mut found = HashMap::new();
    let mut parser = Parser::new();
    let ready = parser.set_language(&tree_sitter_rust::LANGUAGE.into());
    let Some(tree) = ready.ok().and_then(|()| parser.parse(source, None)) else {
        return found;
    };
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        let name = match node.kind() {
            "function_item"
            | "function_signature_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item" => node.child_by_field_name("name"),
            "impl_item" => node.child_by_field_name("type").map(plain),
            _ => None,
        };
        let inside = matches!(node.kind(), "trait_item" | "impl_item");
        if let Some(name) = name.and_then(|name| source.get(name.byte_range())) {
            let end = node.end_position().row + 1;
            let item = Item { name, end, inside };
            found.entry(node.start_position().row).or_insert(item);
        }
        let body = match node.kind() {
            "source_file" => Some(node),
            "mod_item" | "trait_item" | "impl_item" => node.child_by_field_name("body"),
            _ => None,
        };
        if let Some(body) = body {
            let first = nodes.len();
            nodes.extend(body.named_children(&mut body.walk()));
            nodes[first..].reverse();
        }
    }
    found
}

/// The name of a type, without references, modules and parameters.
fn plain(mut node: Node) -> Node {
    while let Some(inner) = ["type", "name", "trait"]
        .iter()
        .find_map(|field| node.child_by_field_name(field))
    {
        node = inner;
    }
    node
}

/// Functions and types, in order. One may contain the next.
pub fn symbols<'a>(source: &'a str, language: &str) -> Vec<Symbol<'a>> {
    let lines: Vec<&str> = source.lines().collect();
    let patterns = match language {
        "python" => &*PYTHON,
        "go" => &*GO,
        "rust" => &*RUST,
        "java" => &*JAVA,
        "javascript" | "typescript" | "c" | "cpp" | "csharp" | "swift" | "kotlin" | "scala"
        | "php" => &*SCRIPT,
        // Ruby and others also use `def` and `class`.
        _ if lines
            .iter()
            .any(|line| PYTHON.iter().any(|(p, _)| p.is_match(line))) =>
        {
            &*PYTHON
        }
        _ => &*SCRIPT,
    };
    let items = match language {
        "rust" => items(source),
        _ => HashMap::new(),
    };
    let mut found = vec![];
    // Types around the current line, with the line after each.
    let mut around: Vec<(&str, usize)> = vec![];
    let mut at = 0;
    while at < lines.len() {
        while around.pop_if(|(_, end)| *end <= at).is_some() {}
        let owner = around.last().map_or("", |(name, _)| name);
        if let Some(&Item { name, end, inside }) = items.get(&at) {
            found.push(Symbol {
                name,
                owner,
                start: at + 1,
                end,
            });
            if inside {
                around.push((name, end));
                at += 1;
            } else {
                at = end;
            }
            continue;
        }
        let matched = patterns
            .iter()
            .find_map(|(p, inside)| Some((p.captures(lines[at])?, *inside)));
        let Some((captures, inside)) = matched else {
            at += 1;
            continue;
        };
        let name = captures.name("name").map_or("", |m| m.as_str());
        // Every Java method belongs to a type, so anything else is a statement.
        if language == "java" && !inside && owner.is_empty() {
            at += 1;
            continue;
        }
        let owner = captures.name("owner").map_or(owner, |m| m.as_str());
        let mut start = at;
        let end = match captures.name("indent") {
            Some(indent) => {
                while start > 0 && lines[start - 1].trim_start().starts_with('@') {
                    start -= 1;
                }
                block_end(&lines, at, indent.len())
            }
            None => brace_end(&lines, at),
        };
        found.push(Symbol {
            name,
            owner,
            start: start + 1,
            end,
        });
        if inside {
            around.push((name, end));
            at += 1;
        } else {
            at = end;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters_are_not_the_body() {
        let source = "function Page({\n  id,\n}: { id: string }) {\n  go({ id })\n}\nconst f = ({ a }) => {\n  a\n}\n";
        let found = symbols(source, "typescript");
        let found: Vec<_> = found.iter().map(|s| (s.name, s.start, s.end)).collect();
        assert_eq!(found, [("Page", 1, 5), ("f", 6, 8)]);
    }

    #[test]
    fn finds_the_owners_of_rust_methods() {
        let source = "\
pub trait Open {
    // }
    fn open(&self) { \"}\"; }
    fn close(&self);
}
impl<T: Into<Vec<u8>>> Open
    for &mut shop::Cart<T>
{
    fn open(&self) {
        fn inner() {}
    }
}
mod deep {
    unsafe impl Send for dyn Shop {}
    pub(crate) extern \"C\" fn free() {}
}
wrap! {
    fn hidden() {
    }
}
";
        let found: Vec<_> = symbols(source, "rust")
            .into_iter()
            .map(|s| (s.owner, s.name, s.start, s.end))
            .collect();
        let expected = [
            ("", "Open", 1, 5),
            ("Open", "open", 3, 3),
            ("Open", "close", 4, 4),
            ("", "Cart", 6, 12),
            ("Cart", "open", 9, 11),
            ("", "Shop", 14, 14),
            ("", "free", 15, 15),
            ("", "hidden", 18, 19),
        ];
        assert_eq!(found, expected);
    }
}
