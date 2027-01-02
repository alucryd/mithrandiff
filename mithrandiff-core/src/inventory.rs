//! Every package a repository's manifests and lockfiles name.
use crate::review::{
    is_manifest,
    packages::{EXACT, NPM_NAME, entries, parsed, python, regex, requirement},
};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::LazyLock,
};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Package {
    pub name: String,
    pub kind: &'static str,
    /// As written, so it may be a range.
    pub version: String,
    /// Only for development, or for Go an indirect dependency.
    pub dev: bool,
    /// Whether OSV.dev may be asked about it. Not for private packages.
    pub scan: bool,
}

fn package(kind: &'static str, name: &str, version: &str, dev: bool) -> Package {
    Package {
        name: name.into(),
        kind,
        version: version.into(),
        dev,
        scan: true,
    }
}

/// An address instead of a version, as in `name @ https://...`, can hold private names.
fn pip(name: &str, version: &str, dev: bool) -> Package {
    let address = version.starts_with('@');
    Package {
        scan: !address,
        ..package("pip", name, if address { "" } else { version }, dev)
    }
}

/// Name to version, in sections that may be for development.
fn declared(data: &Value, kind: &'static str, sections: &[(&str, bool)]) -> Vec<Package> {
    sections
        .iter()
        .flat_map(|(section, dev)| entries(data, section).map(move |entry| (entry, *dev)))
        // Without a vendor it is a platform requirement such as php.
        .filter(|((name, _), _)| kind != "composer" || name.contains('/'))
        .filter_map(|((name, version), dev)| {
            Some(package(kind, name, version.as_str()?.trim(), dev))
        })
        .collect()
}

/// A list of resolved packages.
fn locked(list: &Value, kind: &'static str, dev: bool) -> Vec<Package> {
    let list = list.as_array().into_iter().flatten();
    list.filter_map(|p| {
        Some(package(
            kind,
            p["name"].as_str()?,
            p["version"].as_str()?,
            dev,
        ))
    })
    .filter(|p| !p.name.is_empty())
    .collect()
}

fn requirements(path: &str, content: &str) -> Vec<Package> {
    static EXTRAS: LazyLock<Regex> = LazyLock::new(|| regex(r"\[[^\]]*\]"));
    // Ends at a space, so that hashes and other options stay out.
    static SPEC: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^([A-Za-z0-9][A-Za-z0-9\-_.]*)\s*([=<>!~]=?|===)?\s*([^;#\s]*)"));
    let path = path.to_lowercase();
    let dev = path
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| ["dev", "develop", "development", "test", "tests", "testing"].contains(&word));
    content
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with(['#', '-', '.', '/']))
        .filter_map(|line| {
            let line = EXTRAS.replace_all(line.split('#').next()?, "");
            let found = SPEC.captures(&line)?;
            let operator = found.get(2).map_or("", |m| m.as_str());
            let version = match &found[3] {
                "" => String::new(),
                version => format!("{operator}{version}"),
            };
            Some(pip(&found[1], &version, dev))
        })
        .collect()
}

fn pyproject(data: &Value) -> Vec<Package> {
    let dev = |group: &str| {
        ["dev", "test", "testing", "lint", "docs"].contains(&group.to_lowercase().as_str())
    };
    let project = &data["project"];
    let groups = entries(project, "optional-dependencies").map(|(name, g)| (g, dev(name)));
    let mut found = vec![];
    for (group, dev) in std::iter::once((&project["dependencies"], false)).chain(groups) {
        let specs = group.as_array().into_iter().flatten();
        found.extend(
            specs
                .filter_map(|spec| python(spec.as_str()?))
                .map(|p| pip(&p.name, &p.requirement, dev)),
        );
    }
    let poetry = &data["tool"]["poetry"];
    let groups = entries(poetry, "group").map(|(name, g)| (g, dev(name)));
    for (table, dev) in std::iter::once((poetry, false)).chain(groups) {
        let specs = entries(table, "dependencies").filter(|(name, _)| *name != "python");
        found.extend(specs.map(|(name, spec)| package("pip", name, requirement(spec), dev)));
    }
    found
}

fn cargo(data: &Value) -> Vec<Package> {
    let targets = entries(data, "target").map(|(_, table)| table);
    let mut found = vec![];
    for table in [data, &data["workspace"]].into_iter().chain(targets) {
        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for (name, spec) in entries(table, section) {
                // The workspace root has the version of a crate it shares.
                let shared = spec["workspace"] == true;
                if !(spec.is_string() || spec.is_object()) || shared || spec.get("path").is_some() {
                    continue;
                }
                let name = spec["package"].as_str().unwrap_or(name);
                let version = requirement(spec);
                let mut elsewhere = ["git", "registry", "registry-index"].iter();
                found.push(Package {
                    // A range also accepts releases that fixed a problem.
                    scan: EXACT.is_match(version) && !elsewhere.any(|k| spec.get(k).is_some()),
                    ..package("rust", name, version, section == "dev-dependencies")
                });
            }
        }
    }
    found
}

fn cargo_lock(data: &Value) -> Vec<Package> {
    let crates = data["package"].as_array().into_iter().flatten();
    crates
        .filter_map(|p| {
            // The project's own crates have no source.
            let source = p["source"].as_str()?;
            Some(Package {
                scan: [
                    "registry+https://github.com/rust-lang/crates.io-index",
                    "sparse+https://index.crates.io/",
                ]
                .contains(&source),
                ..package("rust", p["name"].as_str()?, p["version"].as_str()?, false)
            })
        })
        .collect()
}

fn go(content: &str) -> Vec<Package> {
    let mut found = vec![];
    let mut block = false;
    for line in content.lines().map(str::trim) {
        let (spec, comment) = line.split_once("//").unwrap_or((line, ""));
        let spec = spec.trim();
        if spec.starts_with("require (") {
            block = true;
        } else if spec == ")" {
            block = false;
        } else if let Some(spec) = spec.strip_prefix("require ").or(block.then_some(spec))
            && let [name, version] = spec.split_whitespace().collect::<Vec<_>>()[..]
        {
            found.push(package("go", name, version, comment.contains("indirect")));
        }
    }
    found
}

fn docker(content: &str) -> Vec<Package> {
    static FROM: LazyLock<Regex> = LazyLock::new(|| {
        regex(r"(?i)^\s*FROM\s+(?:--platform=\S+\s+)?([^\s-]\S*)(?:\s+AS\s+\S+)?\s*$")
    });
    let images = content.lines().filter_map(|line| FROM.captures(line));
    images
        .map(|found| {
            let image = found.get(1).map_or("", |m| m.as_str());
            // A colon before the last slash belongs to the port.
            let (name, tag) = match image.rsplit_once(':') {
                Some((name, tag))
                    if !tag.contains('/') && !image.starts_with('$') && !image.contains('@') =>
                {
                    (name, tag)
                }
                _ => (image, ""),
            };
            package("docker", name, tag, false)
        })
        .collect()
}

/// A package in an npm lockfile. `old` is the format of npm 6 and before.
fn npm_locked(name: &str, info: &Value, old: bool) -> Option<Package> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        let number = "(?:0|[1-9][0-9]*)";
        let part = format!("(?:{number}|[0-9]*[A-Za-z-][0-9A-Za-z-]*)");
        regex(&format!(
            r"^{number}\.{number}\.{number}(?:-{part}(?:\.{part})*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$"
        ))
    });
    let version = info["version"].as_str().filter(|v| !v.is_empty())?;
    let base = name.rsplit('/').next()?;
    let tarball = format!("/{name}/-/{base}-{version}.tgz");
    // Packages from Git or a folder have a version too.
    let registry = match &info["resolved"] {
        Value::Null => true,
        Value::String(from) => {
            let url = ["https://", "http://"]
                .iter()
                .find_map(|scheme| from.strip_prefix(scheme));
            match url.and_then(|url| url.split(['?', '#']).next()?.split_once('/')) {
                Some((host, path)) => !host.is_empty() && format!("/{path}").ends_with(&tarball),
                None => old && (*from == tarball || *from == tarball[1..]),
            }
        }
        _ => false,
    };
    let set = |key: &str| !matches!(info[key], Value::Null | Value::Bool(false));
    Some(Package {
        scan: registry
            && !["link", "bundled", "inBundle"].into_iter().any(set)
            && info.get("name").is_none_or(|n| n == name)
            && name.len() <= 214
            && version.len() <= 256
            && NPM_NAME.is_match(name)
            && VERSION.is_match(version),
        ..package("npm", name, version, set("dev"))
    })
}

fn package_lock(data: &Value) -> Vec<Package> {
    if data["packages"].is_object() {
        return entries(data, "packages")
            .filter_map(|(path, info)| {
                // Paths elsewhere are the project's own packages.
                let path = format!("/{path}");
                let (_, name) = path.rsplit_once("/node_modules/")?;
                NPM_NAME
                    .is_match(name)
                    .then(|| npm_locked(name, info, false))?
            })
            .collect();
    }
    nested(data)
}

/// Depth first, as Python shows the last version. The parser limits the depth.
fn nested(table: &Value) -> Vec<Package> {
    entries(table, "dependencies")
        .flat_map(|(name, info)| npm_locked(name, info, true).into_iter().chain(nested(info)))
        .collect()
}

/// The packages in a file, each once. Only an npm lockfile may have several
/// versions of one. Empty if the file is invalid.
pub fn packages(path: &str, content: &str) -> Vec<Package> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let data = parsed(name, content).unwrap_or_default();
    let found = match name {
        _ if !is_manifest(path) => vec![],
        "package.json" => declared(
            &data,
            "npm",
            &[
                ("dependencies", false),
                ("devDependencies", true),
                ("peerDependencies", false),
                ("optionalDependencies", false),
            ],
        ),
        "package-lock.json" => package_lock(&data),
        "composer.json" => declared(
            &data,
            "composer",
            &[("require", false), ("require-dev", true)],
        ),
        "composer.lock" => [("packages", false), ("packages-dev", true)]
            .into_iter()
            .flat_map(|(list, dev)| locked(&data[list], "composer", dev))
            .collect(),
        "uv.lock" | "poetry.lock" => locked(&data["package"], "pip", false),
        "pyproject.toml" => pyproject(&data),
        "Cargo.toml" => cargo(&data),
        "Cargo.lock" => cargo_lock(&data),
        "go.mod" => go(content),
        name if name.ends_with(".txt") => requirements(path, content),
        _ => docker(content),
    };
    let several = name == "package-lock.json";
    let mut seen = HashMap::new();
    let mut kept: Vec<Package> = vec![];
    // The last one counts, as in Python.
    for package in found.into_iter().rev() {
        let version = several.then(|| package.version.clone());
        match seen.entry((package.name.clone(), version)) {
            Entry::Occupied(at) => {
                let same: &mut Package = &mut kept[*at.get()];
                same.scan |= several && package.scan;
            }
            Entry::Vacant(slot) => {
                slot.insert(kept.len());
                kept.push(package);
            }
        }
    }
    kept.reverse();
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_know_addresses_and_development_files() {
        let text = "a @ https://corp.test/a.whl\nb==1.0\n";
        let found = packages("devops/requirements.txt", text);
        let found: Vec<_> = found.iter().map(|p| (&*p.version, p.scan, p.dev)).collect();
        assert_eq!(found, [("", false, false), ("==1.0", true, false)]);
        for (path, dev) in [
            ("latest/requirements.txt", false),
            ("tests/requirements.txt", true),
            ("requirements-dev.txt", true),
            ("requirements_test.txt", true),
        ] {
            assert_eq!(packages(path, "b==1.0")[0].dev, dev, "{path}");
        }
        let text = "[project]\ndependencies = ['a @ git+https://corp.test/a']";
        let found = packages("pyproject.toml", text);
        assert_eq!((&*found[0].version, found[0].scan), ("", false));
    }
}
