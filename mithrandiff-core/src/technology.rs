//! What a repository is built with, so that rules can follow it. A file extension
//! does not tell: dbt is SQL and YAML, and MuleSoft is mostly XML.

pub const TECHNOLOGIES: [&str; 4] = ["dataweave", "dbt", "mulesoft", "rust"];

/// Where projects are, as path prefixes: empty for the root, or `finance/`.
#[derive(Default)]
pub struct Projects {
    dbt: Vec<String>,
    mulesoft: Vec<String>,
}

impl Projects {
    pub fn find<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut projects = Self::default();
        for path in paths {
            let (folder, name) = path.split_at(path.rfind('/').map_or(0, |end| end + 1));
            match name {
                "dbt_project.yml" => projects.dbt.push(folder.into()),
                "mule-artifact.json" => projects.mulesoft.push(folder.into()),
                _ => {}
            }
        }
        projects
    }

    /// Whether this file belongs to the technology.
    pub fn uses(&self, technology: &str, path: &str) -> bool {
        let inside = |folders: &[String]| folders.iter().any(|f| path.starts_with(f.as_str()));
        match technology {
            "dbt" => inside(&self.dbt),
            "mulesoft" => inside(&self.mulesoft),
            // Mule flows contain it too.
            "dataweave" => {
                path.ends_with(".dwl") || path.ends_with(".xml") && inside(&self.mulesoft)
            }
            "rust" => path.ends_with(".rs") || path.rsplit('/').next() == Some("Cargo.toml"),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_cover_their_folder_only() {
        let found = Projects::find(["finance/dbt_project.yml", "mule/mule-artifact.json"]);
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
}
