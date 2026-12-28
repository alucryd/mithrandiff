//! Stores the code index in the tables Python uses.
// The caller must not index one repository twice at the same time. Python's
// claims are left out because only one server receives webhooks.
use crate::db::sql;
use crate::{
    Result,
    store::{Store, failed, int, now, stored_owner, text},
};
use mithrandiff_core::{
    index::{Folder, Source, Summary},
    inventory::Package,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// A stored file. An unchanged hash means that it needs no new summary.
#[derive(Debug, PartialEq)]
pub(crate) struct Known {
    pub hash: String,
    pub summary: String,
}

pub(crate) fn hash(content: &str) -> String {
    hex::encode(Sha256::digest(content))
}

fn names(repo: &str) -> Result<(&str, &str)> {
    repo.split_once('/').ok_or("invalid repository")
}

/// Whether PostgreSQL can hold these in an index entry, at most 2704 bytes with
/// the repository and path. A model can return anything as a name.
fn fits(parts: &[&str]) -> bool {
    parts.iter().map(|part| part.len()).sum::<usize>() <= 1000
}

/// Rows of the same table, as one list per column.
pub(crate) fn columns<const N: usize>(
    rows: impl IntoIterator<Item = [String; N]>,
) -> [Vec<String>; N] {
    let mut columns = [const { Vec::new() }; N];
    for row in rows {
        for (column, value) in columns.iter_mut().zip(row) {
            column.push(value);
        }
    }
    columns
}

/// What the dashboard says about missing files, or nothing if there are none.
pub(crate) fn incomplete(missing: usize) -> String {
    match missing {
        0 => String::new(),
        n => format!("{n} files could not be indexed. Update the index to retry"),
    }
}

impl Store {
    /// Start a run. The first value is true if the last one did not finish, so that
    /// this one has to check every file. The second holds the files it missed.
    pub async fn begin_index(&self, repo: &str) -> Result<(bool, Vec<String>)> {
        let (owner, repo) = names(repo)?;
        let owner = &*stored_owner(self.platform, owner);
        let mut tx = self.pool.begin().await.map_err(failed)?;
        let last: Option<(bool, sqlx::types::Json<Vec<String>>)> = tx
            .query_as(
                "SELECT pending, to_jsonb(missing) FROM index_runs WHERE owner=$1 AND repo=$2",
            )
            .sqlite("SELECT pending,missing FROM index_runs WHERE owner=$1 AND repo=$2")
            .bind(owner)
            .bind(repo)
            .fetch_optional()
            .await
            .map_err(failed)?;
        tx.query(
            "INSERT INTO index_runs (owner, repo, token, pending) VALUES ($1,$2,'',TRUE) \
             ON CONFLICT (owner, repo) DO UPDATE SET token='', pending=TRUE",
        )
        .bind(owner)
        .bind(repo)
        .execute()
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(last
            .map(|(pending, missing)| (pending, missing.0))
            .unwrap_or_default())
    }

    /// The index matches the repository, except for the missing files. `changed` moves
    /// the time the dashboard shows.
    pub async fn finish_index(&self, repo: &str, changed: bool, missing: &[String]) -> Result<()> {
        let (owner, repo) = names(repo)?;
        let mut tx = self.pool.begin().await.map_err(failed)?;
        tx.query("UPDATE index_runs SET pending=FALSE, missing=$3 WHERE owner=$1 AND repo=$2")
            .bind(stored_owner(self.platform, owner))
            .bind(repo)
            .array(missing)
            .execute()
            .await
            .map_err(failed)?;
        tx.query(sql!(
            "UPDATE repos SET status=CASE $5 WHEN '' THEN 'ready' ELSE status END, \
             error=$5, updated_at=",
            now,
            ", \
             files_indexed=(SELECT COUNT(*) FROM files WHERE owner=$6 AND repo=$3), \
             last_indexed_at=CASE WHEN $4 THEN ",
            now,
            " ELSE last_indexed_at END \
             WHERE platform=$1 AND owner=$2 AND repo=$3"
        ))
        .bind(self.platform.as_str())
        .bind(owner)
        .bind(repo)
        .bind(changed)
        .bind(incomplete(missing.len()))
        .bind(stored_owner(self.platform, owner))
        .execute()
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)
    }

    /// The first index of a repository ended without covering every file. An
    /// index that was complete once stays usable, and so does its status.
    pub async fn stop_index(&self, repo: &str, status: &str, error: &str) -> Result<()> {
        let (owner, repo) = names(repo)?;
        self.pool
            .query(sql!(
                "UPDATE repos SET status=$4, error=$5, updated_at=",
                now,
                ", \
             files_indexed=(SELECT COUNT(*) FROM files WHERE owner=$6 AND repo=$3), \
             index_mode=CASE WHEN $4='pending' THEN 'none' ELSE index_mode END \
             WHERE platform=$1 AND owner=$2 AND repo=$3 AND status='indexing'"
            ))
            .bind(self.platform.as_str())
            .bind(owner)
            .bind(repo)
            .bind(status)
            .bind(error)
            .bind(stored_owner(self.platform, owner))
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Show that a repository is being indexed, unless it has an index already.
    /// Returns its installation, or None if it is not registered for the active platform.
    pub async fn show_indexing(&self, owner: &str, repo: &str) -> Result<Option<i32>> {
        self.pool
            .query_scalar(sql!(
                "UPDATE repos SET status=CASE status WHEN 'ready' THEN status ELSE 'indexing' END, \
             error='', updated_at=",
                now,
                " WHERE platform=$1 AND owner=$2 AND repo=$3 \
             RETURNING installation_id"
            ))
            .bind(self.platform.as_str())
            .bind(owner)
            .bind(repo)
            .fetch_optional()
            .await
            .map_err(failed)
    }

    /// Whether someone had this repository indexed. Pushes only update.
    pub async fn is_indexed(&self, repo: &str) -> Result<bool> {
        let (owner, repo) = names(repo)?;
        let status: Option<String> = self
            .pool
            .query_scalar("SELECT status FROM repos WHERE platform=$1 AND owner=$2 AND repo=$3")
            .bind(self.platform.as_str())
            .bind(owner)
            .bind(repo)
            .fetch_optional()
            .await
            .map_err(failed)?;
        Ok(matches!(status.as_deref(), Some("ready" | "indexing")))
    }

    /// Every file in the index, by path.
    pub async fn indexed(&self, repo: &str) -> Result<BTreeMap<String, Known>> {
        let (owner, repo) = names(repo)?;
        let owner = &*stored_owner(self.platform, owner);
        let rows: Vec<(String, String, String)> = self
            .pool
            .query_as("SELECT path, content_hash, summary FROM files WHERE owner=$1 AND repo=$2")
            .bind(owner)
            .bind(repo)
            .fetch_all()
            .await
            .map_err(failed)?;
        Ok(rows
            .into_iter()
            .map(|(path, hash, summary)| (path, Known { hash, summary }))
            .collect())
    }

    /// Replace everything known about these files, or nothing on failure.
    pub async fn save_files(&self, repo: &str, files: &[(Source, Summary)]) -> Result<()> {
        let (owner, repo) = names(repo)?;
        let owner = &*stored_owner(self.platform, owner);
        let now = now()?;
        let mut tx = self.pool.begin().await.map_err(failed)?;
        for (file, about) in files {
            tx.query(
                "INSERT INTO files (owner, repo, path, language, summary, content_hash, loc, updated_at) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT (owner, repo, path) DO UPDATE SET \
                 language=EXCLUDED.language, summary=EXCLUDED.summary, \
                 content_hash=EXCLUDED.content_hash, loc=EXCLUDED.loc, updated_at=EXCLUDED.updated_at",
            )
            .bind(owner)
            .bind(repo)
            .bind(&file.path)
            .bind(text(&about.language))
            .bind(text(&about.summary))
            .bind(hash(&file.content))
            .bind(int(file.lines()))
            .bind(now)
            .execute()
            .await
            .map_err(failed)?;

            let symbols = about.symbols.iter().filter(|s| fits(&[&s.name]));
            let symbols = columns(
                symbols.map(|s| [&s.name, &s.kind, &s.signature, &s.description].map(|v| text(v))),
            );
            let imports = columns(
                about
                    .imports
                    .iter()
                    .filter(|i| fits(&[i]))
                    .map(|i| [text(i)]),
            );
            let calls = about.calls.iter().filter(|(a, b, c)| fits(&[a, b, c]));
            let calls = columns(calls.map(|(a, b, c)| [a, b, c].map(|v| text(v))));
            let external = about.external.iter().filter(|((k, t), _)| fits(&[k, t]));
            let external = columns(external.map(|((k, t), about)| [k, t, about].map(|v| text(v))));
            for (delete, insert, lite, values) in [
                (
                    "DELETE FROM symbols WHERE owner=$1 AND repo=$2 AND file_path=$3",
                    "INSERT INTO symbols (owner, repo, file_path, name, kind, signature, description) \
                     SELECT $1, $2, $3, * FROM UNNEST($4::text[], $5::text[], $6::text[], $7::text[]) \
                     ON CONFLICT DO NOTHING",
                    "INSERT INTO symbols(owner,repo,file_path,name,kind,signature,description)
                     SELECT $1,$2,$3,value,$5 ->> key,$6 ->> key,$7 ->> key FROM json_each($4) WHERE true
                     ON CONFLICT DO NOTHING",
                    &symbols[..],
                ),
                (
                    "DELETE FROM imports WHERE owner=$1 AND repo=$2 AND source_path=$3",
                    "INSERT INTO imports (owner, repo, source_path, target_path) \
                     SELECT $1, $2, $3, * FROM UNNEST($4::text[]) ON CONFLICT DO NOTHING",
                    "INSERT INTO imports(owner,repo,source_path,target_path)
                     SELECT $1,$2,$3,value FROM json_each($4) WHERE true
                     ON CONFLICT DO NOTHING",
                    &imports[..],
                ),
                (
                    "DELETE FROM symbol_refs WHERE owner=$1 AND repo=$2 AND source_path=$3",
                    "INSERT INTO symbol_refs (owner, repo, source_path, source_symbol, target_path, target_symbol) \
                     SELECT $1, $2, $3, * FROM UNNEST($4::text[], $5::text[], $6::text[]) \
                     ON CONFLICT DO NOTHING",
                    "INSERT INTO symbol_refs(owner,repo,source_path,source_symbol,target_path,target_symbol)
                     SELECT $1,$2,$3,value,$5 ->> key,$6 ->> key FROM json_each($4) WHERE true
                     ON CONFLICT DO NOTHING",
                    &calls[..],
                ),
                (
                    "DELETE FROM external_refs WHERE owner=$1 AND repo=$2 AND file_path=$3",
                    "INSERT INTO external_refs (owner, repo, file_path, kind, target, description) \
                     SELECT $1, $2, $3, * FROM UNNEST($4::text[], $5::text[], $6::text[]) \
                     ON CONFLICT DO NOTHING",
                    "INSERT INTO external_refs(owner,repo,file_path,kind,target,description)
                     SELECT $1,$2,$3,value,$5 ->> key,$6 ->> key FROM json_each($4) WHERE true
                     ON CONFLICT DO NOTHING",
                    &external[..],
                ),
            ] {
                for (query, lite, values) in [(delete, delete, &[][..]), (insert, lite, values)] {
                    let mut query = tx
                        .query(query)
                        .sqlite(lite)
                        .bind(owner)
                        .bind(repo)
                        .bind(&file.path);
                    for column in values {
                        query = query.array(column);
                    }
                    query.execute().await.map_err(failed)?;
                }
            }
        }
        tx.commit().await.map_err(failed)
    }

    pub async fn remove_files(&self, repo: &str, paths: &[String]) -> Result<()> {
        let (owner, repo) = names(repo)?;
        let owner = &*stored_owner(self.platform, owner);
        let mut tx = self.pool.begin().await.map_err(failed)?;
        for query in [
            sql!("DELETE FROM files WHERE owner=$1 AND repo=$2 AND path", [list "$3"]),
            sql!("DELETE FROM symbols WHERE owner=$1 AND repo=$2 AND file_path", [list "$3"]),
            sql!("DELETE FROM imports WHERE owner=$1 AND repo=$2 AND source_path", [list "$3"]),
            sql!("DELETE FROM symbol_refs WHERE owner=$1 AND repo=$2 AND source_path", [list "$3"]),
            sql!("DELETE FROM external_refs WHERE owner=$1 AND repo=$2 AND file_path", [list "$3"]),
        ] {
            tx.query(query)
                .bind(owner)
                .bind(repo)
                .array(paths)
                .execute()
                .await
                .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }

    /// Replace the packages of these files, or nothing on failure. `listed` has
    /// every manifest in the repository, if known, and removes all others.
    pub async fn save_packages(
        &self,
        repo: &str,
        files: &[(String, Vec<Package>)],
        listed: Option<&Vec<String>>,
    ) -> Result<()> {
        let (owner, repo) = names(repo)?;
        let owner = &*stored_owner(self.platform, owner);
        let now = now()?;
        let mut tx = self.pool.begin().await.map_err(failed)?;
        if let Some(listed) = listed {
            tx.query(
                sql!("DELETE FROM package_manifests WHERE owner=$1 AND repo=$2 AND file_path", [except "$3"]),
            )
            .bind(owner)
            .bind(repo)
            .array(listed)
            .execute()
            .await
            .map_err(failed)?;
        }
        for (path, packages) in files {
            tx.query("DELETE FROM package_manifests WHERE owner=$1 AND repo=$2 AND file_path=$3")
                .bind(owner)
                .bind(repo)
                .bind(path)
                .execute()
                .await
                .map_err(failed)?;
            let packages: Vec<_> = packages.iter().filter(|p| fits(&[&p.name])).collect();
            let flags = |flag: fn(&Package) -> bool| -> Vec<i32> {
                packages.iter().map(|p| i32::from(flag(p))).collect()
            };
            let [names, kinds, versions] = columns(
                packages
                    .iter()
                    .map(|p| [&*p.name, p.kind, &*p.version].map(text)),
            );
            // In this order, as the dashboard shows the last version in a lockfile.
            tx.query(
                "INSERT INTO package_manifests \
                 (owner, repo, file_path, updated_at, name, kind, version, is_dev, scan_eligible) \
                 SELECT $1, $2, $3, $4, name, kind, version, dev, scan \
                 FROM UNNEST($5::text[], $6::text[], $7::text[], $8::int[], $9::int[]) \
                 WITH ORDINALITY AS p (name, kind, version, dev, scan, n) ORDER BY n",
            )
            .sqlite("INSERT INTO package_manifests(owner,repo,file_path,updated_at,name,kind,version,is_dev,scan_eligible)
                     SELECT $1,$2,$3,$4,value,$6 ->> key,$7 ->> key,$8 ->> key,$9 ->> key FROM json_each($5) ORDER BY key")
            .bind(owner)
            .bind(repo)
            .bind(path)
            .bind(now)
            .array(names)
            .array(kinds)
            .array(versions)
            .array(flags(|p| p.dev))
            .array(flags(|p| p.scan))
            .execute()
            .await
            .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }

    pub async fn save_conventions(&self, repo: &str, rules: &str) -> Result<()> {
        let (owner, repo) = names(repo)?;
        self.pool
            .query("UPDATE repos SET conventions=$4 WHERE platform=$1 AND owner=$2 AND repo=$3")
            .bind(self.platform.as_str())
            .bind(owner)
            .bind(repo)
            .bind(text(rules))
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Forget all folders but these, whose files are gone or have no summary.
    pub async fn keep_folders(&self, repo: &str, paths: &[String]) -> Result<()> {
        let (owner, repo) = names(repo)?;
        let owner = &*stored_owner(self.platform, owner);
        self.pool
            .query(
                sql!("DELETE FROM directories WHERE owner=$1 AND repo=$2 AND path", [except "$3"]),
            )
            .bind(owner)
            .bind(repo)
            .array(paths)
            .execute()
            .await
            .map(|_| ())
            .map_err(failed)
    }

    /// Store descriptions by path. Folders without one keep what they had.
    pub async fn save_folders(
        &self,
        repo: &str,
        folders: &[Folder],
        descriptions: &BTreeMap<String, String>,
    ) -> Result<()> {
        let (owner, repo) = names(repo)?;
        let owner = &*stored_owner(self.platform, owner);
        let now = now()?;
        let mut tx = self.pool.begin().await.map_err(failed)?;
        for folder in folders {
            let Some(summary) = descriptions.get(&folder.path) else {
                continue;
            };
            tx.query(
                "INSERT INTO directories (owner, repo, path, summary, file_count, updated_at) \
                 VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT (owner, repo, path) DO UPDATE SET \
                 summary=EXCLUDED.summary, file_count=EXCLUDED.file_count, updated_at=EXCLUDED.updated_at",
            )
            .bind(owner)
            .bind(repo)
            .bind(&folder.path)
            .bind(text(summary))
            .bind(int(folder.files))
            .bind(now)
            .execute()
            .await
            .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mithrandiff_core::index::{folders, summaries};

    /// `test_store.py` runs this between Python's writes and reads.
    #[tokio::test]
    #[ignore = "needs the database that compat/test_store.py starts"]
    async fn index_storage() {
        let store = Store::open(&std::env::var("MITHRANDIFF_TEST_DATABASE").unwrap())
            .await
            .unwrap();
        let repo = "demo/indexed";
        let known = store.indexed(repo).await.unwrap();
        assert_eq!(known["a/old.py"].hash, hash("old"));
        assert_eq!(known["a/old.py"].summary, "Old");

        // Python left its last run unfinished.
        assert!(store.begin_index(repo).await.unwrap().0);
        let missing = ["b.py".to_owned()];
        store.finish_index(repo, false, &missing).await.unwrap();
        let last = store.begin_index(repo).await.unwrap();
        assert_eq!(last, (false, missing.to_vec()));
        // An interrupted run does not forget them.
        let last = store.begin_index(repo).await.unwrap();
        assert_eq!(last, (true, missing.to_vec()));

        let reply = std::env::var("MITHRANDIFF_TEST_REPLY").unwrap();
        let source = |path: &str, content: &str| Source {
            path: path.into(),
            content: content.into(),
        };
        let files = [source("a/app.py", "one\ntwo"), source("root.py", "é\n")];
        let mut found: Vec<_> = files
            .iter()
            .cloned()
            .zip(summaries(&reply, &files))
            .collect();
        assert_eq!(found.len(), 2);
        let small = source("a/small.py", "");
        found.push((small.clone(), small.without_summary()));
        store.save_files(repo, &found).await.unwrap();
        store
            .remove_files(repo, &["a/old.py".into(), "unknown.py".into()])
            .await
            .unwrap();

        let known = store.indexed(repo).await.unwrap();
        let summaries = known.into_iter().map(|(p, k)| (p, k.summary)).collect();
        let groups = folders(&summaries, None);
        let described = BTreeMap::from([("a".into(), "New folder".into())]);
        store
            .save_folders(repo, &groups[0], &described)
            .await
            .unwrap();
        store.finish_index(repo, false, &[]).await.unwrap();
    }
}
