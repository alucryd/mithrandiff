//! Finds functions and types in source code, by common patterns.
use super::packages::regex;
use regex::Regex;
use serde::Serialize;
use std::sync::LazyLock;
use tree_sitter::{Node, Parser, Tree};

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
/// For languages with braces, and for scripts where the parser finds nothing.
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
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| regex(r#"'(?:\\.|[^'\\])'|"(?:\\.|[^"\\])*""#));
    if lines[start].contains(';') && !lines[start].contains('{') {
        return start + 1; // Only a declaration.
    }
    let mut depth = 0;
    for (at, line) in lines.iter().enumerate().skip(start) {
        for c in QUOTED.replace_all(line, "").chars() {
            match c {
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

/// A function or type that the parser found.
struct Item<'a> {
    symbol: Symbol<'a>,
    /// Whether to look for others inside.
    inside: bool,
}

/// None for languages without a parser here.
fn parse(source: &str, language: &str) -> Option<Tree> {
    let grammars = match language {
        "rust" => vec![tree_sitter_rust::LANGUAGE],
        "python" => vec![tree_sitter_python::LANGUAGE],
        // Only the second one knows the cast `<a>b`.
        "typescript" | "javascript" => vec![
            tree_sitter_typescript::LANGUAGE_TSX,
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        ],
        _ => return None,
    };
    let mut parser = Parser::new();
    let mut trees = grammars.into_iter().filter_map(|grammar| {
        parser.set_language(&grammar.into()).ok()?;
        parser.parse(source, None)
    });
    let first = trees.next()?;
    if !first.root_node().has_error() {
        return Some(first);
    }
    let valid = trees.find(|tree| !tree.root_node().has_error());
    Some(valid.unwrap_or(first))
}

/// The code with spaces for its comments and the text of its strings, where the parser
/// knows the language.
pub(super) fn code_only(source: &str, language: &str) -> String {
    let Some(tree) = parse(source, language) else {
        return source.to_owned();
    };
    let mut bytes = source.as_bytes().to_vec();
    let mut nodes = vec![tree.root_node()];
    while let Some(node) = nodes.pop() {
        if let Some(name) = node
            .child_by_field_name("name")
            .filter(|_| is_type_literal(&node))
        {
            blank(&mut bytes[name.byte_range()]);
        }
        match node.kind() {
            "comment" | "line_comment" | "block_comment" | "string_literal"
            | "raw_string_literal" | "string_content" | "string_fragment" | "regex_pattern"
            | "jsx_text" => blank(&mut bytes[node.byte_range()]),
            // A type can be in quotes.
            "type" if language == "python" => {}
            _ => nodes.extend(node.children(&mut node.walk())),
        }
    }
    String::from_utf8(bytes).unwrap_or_else(|_| source.to_owned())
}

fn blank(text: &mut [u8]) {
    text.iter_mut()
        .filter(|byte| **byte != b'\n')
        .for_each(|byte| *byte = b' ');
}

/// What is around a value of a script without changing it, as in `({}) as const`.
fn is_wrapper(node: &Node) -> bool {
    matches!(
        node.kind(),
        "parenthesized_expression"
            | "as_expression"
            | "satisfies_expression"
            | "non_null_expression"
    )
}

/// Whether this only says what a value has, as in `api as { open(): void }`.
fn is_type_literal(node: &Node) -> bool {
    node.kind() == "method_signature" && node.parent().is_some_and(|n| n.kind() == "object_type")
}

/// The functions and types of Rust code outside macros, or of a script, in order.
fn items<'a>(source: &'a str, language: &str) -> Vec<Item<'a>> {
    let mut found = vec![];
    let Some(tree) = parse(source, language) else {
        return found;
    };
    let is_script = language != "rust";
    // With the type around each.
    let mut nodes = vec![(tree.root_node(), "")];
    while let Some((node, owner)) = nodes.pop() {
        let mut is_class = false;
        let name = match node.kind() {
            _ if is_type_literal(&node) => None,
            "function_item"
            | "function_signature_item"
            | "struct_item"
            | "enum_item"
            | "union_item"
            | "trait_item" => node.child_by_field_name("name"),
            "impl_item" => node.child_by_field_name("type").map(plain),
            "function_declaration"
            | "generator_function_declaration"
            | "function_signature"
            | "class_declaration"
            | "abstract_class_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "type_alias_declaration"
            | "method_definition"
            | "method_signature"
            | "abstract_method_signature" => node.child_by_field_name("name"),
            // As in `const add = () => {}` or `const Cart = class {}`.
            "variable_declarator" | "public_field_definition" => {
                let mut value = node.child_by_field_name("value");
                while let Some(outer) = value.filter(is_wrapper) {
                    value = outer.named_child(0);
                }
                let value = value.map(|value| value.kind());
                is_class = value == Some("class");
                let functions = [
                    "arrow_function",
                    "function_expression",
                    "generator_function",
                ];
                value
                    .filter(|kind| is_class || functions.contains(kind))
                    .and_then(|_| node.child_by_field_name("name"))
            }
            _ => None,
        };
        let inside = is_class
            || matches!(
                node.kind(),
                "trait_item"
                    | "impl_item"
                    | "class_declaration"
                    | "abstract_class_declaration"
                    | "interface_declaration"
            );
        let name = name.and_then(|name| source.get(name.byte_range()));
        if let Some(name) = name {
            let symbol = Symbol {
                name,
                owner,
                start: node.start_position().row + 1,
                end: node.end_position().row + 1,
            };
            found.push(Item { symbol, inside });
        }
        let body = match node.kind() {
            "source_file" => Some(node),
            "mod_item" | "trait_item" | "impl_item" => node.child_by_field_name("body"),
            _ => (is_script && (inside || name.is_none())).then_some(node),
        };
        if let Some(body) = body {
            let first = nodes.len();
            let owner = match node.kind() {
                // The functions in it belong to what holds it, as in `const api = {}`.
                "object" | "class" => {
                    let mut holder = node.parent();
                    while let Some(wrapper) = holder.filter(is_wrapper) {
                        holder = wrapper.parent();
                    }
                    let field = |name| holder.and_then(|holder| holder.child_by_field_name(name));
                    let name = field("name").or_else(|| field("key"));
                    let name = name.and_then(|name| source.get(name.byte_range()));
                    name.unwrap_or("object")
                }
                _ => name.filter(|_| inside).unwrap_or(owner),
            };
            let mut cursor = body.walk();
            let inner = body.named_children(&mut cursor);
            nodes.extend(inner.map(|node| (node, owner)));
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
        "rust" | "typescript" | "javascript" => items(source, language),
        _ => vec![],
    };
    let mut items = items.into_iter().peekable();
    // The line after the last function that the parser found.
    let mut covered = 0;
    let mut found = vec![];
    // Types around the current line, with the line after each.
    let mut around: Vec<(&str, usize)> = vec![];
    let mut at = 0;
    while at < lines.len() {
        while around.pop_if(|(_, end)| *end <= at).is_some() {}
        // One line can have several.
        while let Some(Item { symbol, inside }) = items.next_if(|item| item.symbol.start <= at + 1)
        {
            if inside {
                around.push((symbol.name, symbol.end));
                covered = covered.max(at + 1);
            } else {
                covered = covered.max(symbol.end);
            }
            found.push(symbol);
        }
        if at < covered {
            at += 1;
            continue;
        }
        let owner = around.last().map_or("", |(name, _)| name);
        let matched = patterns
            .iter()
            .find_map(|(p, inside)| Some((p.captures(lines[at])?, *inside)));
        let Some((captures, inside)) = matched else {
            at += 1;
            continue;
        };
        let name = captures.name("name").map_or("", |m| m.as_str());
        // Every Java method belongs to a type, so anything else is a statement. So is
        // what starts with a keyword, such as `return total(x);`.
        let word = lines[at].split_whitespace().next().unwrap_or_default();
        let statement = ["return", "throw", "assert", "yield", "new", "else"].contains(&word);
        if language == "java" && !inside && (owner.is_empty() || statement) {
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
    fn java_statements_are_no_methods() {
        let source = "class Cart {\n  int total(int x) {\n    return sum(x);\n  }\n  return sum(x);\n  throw make(x);\n  else if (x) {\n  List<Item> items() {\n  }\n}\n";
        let found = symbols(source, "java");
        let names: Vec<_> = found.iter().map(|s| s.name).collect();
        assert_eq!(names, ["Cart", "total", "items"]);
    }

    #[test]
    fn parameters_are_not_the_body() {
        let source = "function Page({\n  id,\n}: { id: string }) {\n  go({ id })\n}\nconst f = ({ a }) => {\n  a\n}\n";
        let found = symbols(source, "typescript");
        let found: Vec<_> = found.iter().map(|s| (s.name, s.start, s.end)).collect();
        assert_eq!(found, [("Page", 1, 5), ("f", 6, 8)]);
    }

    #[test]
    fn finds_functions_and_types_of_scripts() {
        let source = "\
export function f(a = \"(\"): { x: number } { return { x: 1 }; }
function g() {}
export abstract class Cart<T> {
  total = () => {
    return 1
  }
  constructor(private a: { b: string }) {}
  add(item: T): { b: T } {
    const inner = () => 1
  }
}
interface Shop {
  open(): void
}
describe('a', () => {
  const help = function () {
  }
})
const cast = <T,>(a: T) => a
";
        let found: Vec<_> = symbols(source, "typescript")
            .into_iter()
            .map(|s| (s.owner, s.name, s.start, s.end))
            .collect();
        let expected = [
            ("", "f", 1, 1),
            ("", "g", 2, 2),
            ("", "Cart", 3, 11),
            ("Cart", "total", 4, 6),
            ("Cart", "constructor", 7, 7),
            ("Cart", "add", 8, 10),
            ("", "Shop", 12, 14),
            ("Shop", "open", 13, 13),
            ("", "help", 16, 17),
            ("", "cast", 19, 19),
        ];
        assert_eq!(found, expected);
        let source = "class A { a() {} } function b() {\n} class C { c() {} }";
        let found = symbols(source, "javascript");
        let found: Vec<_> = found.iter().map(|s| (s.owner, s.name, s.start)).collect();
        let expected = [
            ("", "A", 1),
            ("A", "a", 1),
            ("", "b", 1),
            ("", "C", 2),
            ("C", "c", 2),
        ];
        assert_eq!(found, expected);
        let source = "const api = { open() {}, b: { c() {} } }\nuse({ d() {} })";
        let found = symbols(source, "javascript");
        let found: Vec<_> = found.iter().map(|s| (s.owner, s.name)).collect();
        assert_eq!(found, [("api", "open"), ("b", "c"), ("object", "d")]);
        let source = "const Cart = class { add() {} }\nuse(class { b() {} })";
        let found = symbols(source, "typescript");
        let found: Vec<_> = found.iter().map(|s| (s.owner, s.name)).collect();
        assert_eq!(found, [("", "Cart"), ("Cart", "add"), ("object", "b")]);
        let source = "const A = (class { a() {} });\nconst f = ((function () {}));
            const b = ({ c() {} }) as const;\nconst d = { e() {} } satisfies D;
            const g = (class { h() {} })! as { h(): void };\nuse(x as { i(): void });";
        let found = symbols(source, "typescript");
        let found: Vec<_> = found.iter().map(|s| (s.owner, s.name)).collect();
        let expected = [
            ("", "A"),
            ("A", "a"),
            ("", "f"),
            ("b", "c"),
            ("d", "e"),
            ("", "g"),
            ("g", "h"),
        ];
        assert_eq!(found, expected);
        // Other languages are found by their braces.
        let source = "function f(a = \"{\") {\n  '\"'; {\"\\\"}\"}\n}\nfunction g() {}\n";
        let found = symbols(source, "php");
        assert_eq!(found.iter().map(|s| s.end).collect::<Vec<_>>(), [3, 4]);
        let found = symbols("function f(a = \"(\") {\n}\nfunction g() {}\n", "php");
        assert_eq!(found.iter().map(|s| s.end).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn leaves_only_code() {
        for (language, source, code) in [
            (
                "rust",
                "f(\"é a\"); // a\nr\"a\"; a",
                "f(     );     \n    ; a",
            ),
            (
                "typescript",
                "`a ${a}`; /a/; 'a' /* a\na */",
                "`  ${a}`; / /; ' '     \n    ",
            ),
            ("javascript", "x = <b c={a}>a</b>", "x = <b c={a}> </b>"),
            ("typescript", "x = <a>'a'", "x = <a>' '"),
            ("typescript", "x as { a(): a }", "x as {  (): a }"),
            (
                "python",
                "def f(b: 'a'): f'a {a}' # a",
                "def f(b: 'a'): f'  {a}'    ",
            ),
            ("go", "a // a", "a // a"),
        ] {
            let found = code_only(source, language);
            assert_eq!(found.replace(' ', ""), code.replace(' ', ""), "{language}");
            assert_eq!(found.len(), source.len());
        }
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
