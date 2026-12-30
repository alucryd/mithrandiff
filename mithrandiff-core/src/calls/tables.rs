//! Tables of a database: which ones a query in the code names, and which ones a migration
//! changes. Not with a parser, as queries in code are often in pieces, for any database.
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};

/// Stands for the file in links to a table. A table is not in one file, as each migration
/// can change it. The query of a review has it too.
pub(super) const TABLE: &str = "table:";

/// A name, which can have a schema and quotes.
const NAME: &str =
    r#"\s+(?:only\s+|if\s+(?:not\s+)?exists\s+)?(?:["`\[]?\w+["`\]]?\.)?["`\[]?([a-z_]\w*)"#;

fn all(words: &Regex, text: &str) -> BTreeSet<String> {
    let names = words
        .captures_iter(text)
        .map(|found| found[1].to_lowercase());
    // As in `DO UPDATE SET` and `ON DELETE SET NULL`.
    names
        .filter(|name| !matches!(&**name, "set" | "select" | "on"))
        .collect()
}

/// The tables in a string of the code.
pub(super) fn queried(text: &str) -> BTreeSet<String> {
    static UPPER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"\b(?:FROM|JOIN|INTO|UPDATE|TABLE)(?i:{NAME})")).unwrap()
    });
    static QUERY: LazyLock<Regex> = LazyLock::new(|| {
        let start = r"^\s*(?:select|insert|update|delete|with|create|alter|drop)\s";
        Regex::new(&format!("(?i){start}")).unwrap()
    });
    static ANY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)\b(?:from|join|into|update|table){NAME}")).unwrap()
    });
    // Escapes as the code writes them would be part of the next word.
    let text = text.trim_matches(['"', '\'']).replace("\\\"", "\"");
    let text = ["\\n", "\\t", "\\\r", "\\\n"]
        .iter()
        .fold(text, |text, escape| text.replace(escape, " "));
    // Other text also has words such as "from".
    all(if QUERY.is_match(&text) { &ANY } else { &UPPER }, &text)
}

/// The tables that the lines of a patch create, change or fill.
pub fn changed(patch: &str) -> BTreeSet<String> {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        let words = r"table|update(?:\s+or\s+\w+)?|into|delete\s+from|rename\s+to|index\b[^;()]*?\son|trigger\b[^;()]*?\son";
        Regex::new(&format!(r"(?i)\b(?:{words}){NAME}")).unwrap()
    });
    let lines = patch.lines().map(|line| {
        let line = line.strip_prefix(['+', '-', ' ']).unwrap_or(line);
        line.split_once("--").map_or(line, |(code, _)| code)
    });
    all(&WORDS, &lines.collect::<Vec<_>>().join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tables() {
        for (text, tables) in [
            ("SELECT * FROM roms r JOIN \"games\" g ON 1", "games roms"),
            (" LEFT JOIN public.systems", "systems"),
            (
                "INSERT INTO roms (id) VALUES (1) ON CONFLICT DO UPDATE SET a = 1",
                "roms",
            ),
            ("select a from roms\njoin games", "games roms"),
            ("Could not select a file from disk, update it", ""),
            ("DELETE FROM `Roms`", "roms"),
            (r"SELECT 1\nFROM\troms", "roms"),
        ] {
            let found: Vec<_> = queried(text).into_iter().collect();
            assert_eq!(found.join(" "), tables, "{text}");
        }
        let patch = "@@ -0,0 +1,9 @@\n+-- Rebuilds the table roms\n+CREATE TABLE IF NOT EXISTS new_files (\n+  a INTEGER REFERENCES systems(id) ON DELETE SET NULL);\n+INSERT INTO new_files SELECT * FROM romfiles;\n-ALTER TABLE games ADD x INTEGER;\n+ALTER TABLE new_files RENAME TO files;\n+CREATE UNIQUE INDEX by_path\n+  ON headers (path);\n+update or ignore settings set a = 1;";
        let found: Vec<_> = changed(patch).into_iter().collect();
        assert_eq!(
            found,
            ["files", "games", "headers", "new_files", "settings"]
        );
    }
}
