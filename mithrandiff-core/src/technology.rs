//! What a repository is built with, so that rules can follow it. A file extension
//! does not always tell: dbt is SQL and YAML, and MuleSoft is mostly XML.
use crate::review::{globs, language};
use globset::GlobSet;
use serde::Deserialize;
use std::{collections::BTreeMap, sync::LazyLock};

/// The dashboard reads the same file for the names it shows.
#[derive(Deserialize)]
struct Entry {
    name: String,
    /// Languages of files that belong to it anywhere.
    #[serde(default)]
    languages: Vec<String>,
    /// Patterns for more files, for the whole path or the name.
    #[serde(default)]
    files: Vec<String>,
    /// Files at the root of a project.
    #[serde(default)]
    markers: Vec<String>,
    /// Languages of a project's files that belong to it, or all if empty.
    #[serde(default)]
    inside: Vec<String>,
}

struct Technology {
    entry: Entry,
    files: GlobSet,
}

static ALL: LazyLock<Vec<Technology>> = LazyLock::new(|| {
    let entries: Vec<Entry> =
        serde_json::from_str(include_str!("technologies.json")).expect("valid technologies");
    let compile = |entry: Entry| Technology {
        files: globs(&entry.files).expect("valid file patterns"),
        entry,
    };
    entries.into_iter().map(compile).collect()
});

fn find(name: &str) -> Option<&'static Technology> {
    ALL.iter().find(|t| t.entry.name == name)
}

pub fn known(name: &str) -> bool {
    find(name).is_some()
}

/// Whether finding its files takes the paths of the whole repository.
pub fn has_projects(name: &str) -> bool {
    find(name).is_some_and(|t| !t.entry.markers.is_empty())
}

/// Where projects are, as path prefixes: empty for the root, or `finance/`.
#[derive(Default)]
pub struct Projects(BTreeMap<&'static str, Vec<String>>);

impl Projects {
    pub fn find<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut projects = Self::default();
        for path in paths {
            for Technology { entry, .. } in ALL.iter() {
                for marker in &entry.markers {
                    if let Some(folder) = path.strip_suffix(marker.as_str())
                        && (folder.is_empty() || folder.ends_with('/'))
                    {
                        let folders = projects.0.entry(&entry.name).or_default();
                        folders.push(folder.into());
                    }
                }
            }
        }
        projects
    }

    /// Whether this file belongs to the technology.
    pub fn uses(&self, technology: &str, path: &str) -> bool {
        find(technology).is_some_and(|t| self.has(t, path, language(path)))
    }

    /// The technologies that these files belong to.
    pub fn detected<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
        let mut missing: Vec<_> = ALL.iter().collect();
        for path in paths {
            let language = language(path);
            missing.retain(|t| !self.has(t, path, language));
        }
        let names = ALL.iter().map(|t| t.entry.name.as_str());
        names
            .filter(|name| !missing.iter().any(|t| t.entry.name == *name))
            .collect()
    }

    fn has(&self, Technology { entry, files }: &Technology, path: &str, language: &str) -> bool {
        let one_of = |languages: &[String]| languages.iter().any(|l| l == language);
        let folders = self.0.get(entry.name.as_str());
        let name = path.rsplit('/').next().unwrap_or(path);
        one_of(&entry.languages)
            || files.is_match(path)
            || files.is_match(name)
            || (entry.inside.is_empty() || one_of(&entry.inside))
                && folders.is_some_and(|all| all.iter().any(|f| path.starts_with(f.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn markers_cover_their_folder_only() {
        let found = Projects::find([
            "finance/dbt_project.yml",
            "mule/mule-artifact.json",
            "shop/bin/rails",
            "web/next.config.ts",
        ]);
        for (technology, path, expected) in [
            ("dbt", "finance/models/sales.sql", true),
            ("dbt", "finance/models/sales.yml", true),
            ("dbt", ".github/workflows/ci.yml", false),
            ("dbt", "finance2/a.sql", false),
            ("mulesoft", "mule/src/main/mule/api.xml", true),
            ("mulesoft", "pom.xml", false),
            ("dataweave", "mule/src/main/mule/api.xml", true),
            ("dataweave", "pom.xml", false),
            ("dataweave", "shared/map.dwl", true),
            ("rust", "crates/a/Cargo.toml", true),
            ("rust", "docs/a.md", false),
            ("sql", "finance/models/sales.sql", true),
            ("rails", "shop/app/models/cart.rb", true),
            ("rails", "tools/a.rb", false),
            ("ruby", "tools/a.rb", true),
            ("nextjs", "web/app/page.tsx", true),
            ("nextjs", "web/README.md", false),
            ("react", "web/app/page.tsx", true),
            ("react", "web/app/api.ts", false),
            ("docker", "a/Dockerfile.dev", true),
            ("docker", "a/compose.prod.yaml", true),
            ("github-actions", ".github/workflows/ci.yml", true),
            ("github-actions", "ci.yml", false),
            ("cpp", "src/a.h", true),
            ("other", "finance/a.sql", false),
        ] {
            assert_eq!(
                found.uses(technology, path),
                expected,
                "{technology} {path}"
            );
        }
        assert!(Projects::find(["dbt_project.yml"]).uses("dbt", "models/a.sql"));
        assert!(!Projects::find(["not_dbt_project.yml"]).uses("dbt", "a.sql"));
    }

    /// A name with a typo would never match, without any error.
    #[test]
    fn every_technology_can_be_found() {
        let names: Vec<_> = ALL.iter().map(|t| &t.entry.name).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), names.len());
        let data: Value = serde_json::from_str(include_str!("review/data.json")).unwrap();
        let known = ["extensions", "filenames"].map(|key| data[key].as_object().unwrap());
        let languages: Vec<_> = known
            .iter()
            .flat_map(|k| k.values().flat_map(Value::as_str))
            .collect();
        for Technology { entry, .. } in ALL.iter() {
            // Rules store the names in a list with commas.
            assert!(!entry.name.contains(','));
            let clues = [&entry.languages, &entry.files, &entry.markers];
            assert!(clues.iter().any(|c| !c.is_empty()), "{}", entry.name);
            for language in entry.languages.iter().chain(&entry.inside) {
                assert!(languages.contains(&language.as_str()), "{language}");
            }
        }
        let paths = ["dbt_project.yml", "a.rs", "b.go"];
        let found = Projects::find(paths).detected(paths);
        assert_eq!(found, ["dbt", "go", "rust"]);
    }
}
