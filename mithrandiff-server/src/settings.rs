//! Settings an admin can change while the server runs. The dashboard's values
//! replace the deployment YAML's, as in Python.
use crate::{
    Result,
    local::Local,
    model::{Model, Steps},
    walkthrough::Mode,
    webhook::Policy,
};
use mithrandiff_core::{
    confidence::Score,
    index::Scope,
    review::{Config, Plan},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::{collections::BTreeMap, time::Duration};

/// What the dashboard stores for a repository.
pub(crate) struct Dashboard {
    /// The Settings page, with the structure of the YAML.
    pub overrides: Option<String>,
    pub model: Option<String>,
    pub security: Option<String>,
    pub thinking: Option<String>,
    pub steps: Steps,
    pub indexing: Option<String>,
    /// For indexing, as JSON.
    pub temperature: Option<String>,
    /// The repository's Review Policy tab.
    pub branches: Option<String>,
    /// Its Scope tab, as JSON.
    pub excluded: Option<String>,
    pub technologies: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Review {
    model_slots: usize,
    max_concurrent_reviews: usize,
    review_on_synchronize: Option<bool>,
    min_merge_confidence: u8,
    ci_wait_minutes: Option<u8>,
    walkthrough: Option<bool>,
    pr_summary: Mode,
    auto_resolve_conversations: Option<bool>,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub(crate) struct Index {
    pub llm_concurrency: usize,
    /// In bytes. Zero means no limit.
    pub max_file_size: usize,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            llm_concurrency: 8,
            max_file_size: 1024 * 1024,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Settings {
    pub config: Config,
    pub policy: Policy,
    pub model: Model,
    pub index: Index,
    /// Requests the model server handles at once, or zero for the limits below.
    pub slots: usize,
    /// Reviews running at once, or zero for no limit.
    pub limit: usize,
    pub on_sync: bool,
    pub minimum: Option<Score>,
    /// How long the self-check waits for CI.
    pub patience: Duration,
    pub walkthrough: bool,
    pub pr_summary: Mode,
    pub auto_resolve: bool,
    /// Whether the repository uses a technology, where an admin decided it.
    pub technologies: BTreeMap<String, bool>,
    /// Why the repository's own exclusions are unknown. See `excluded`.
    pub unscoped: Option<&'static str>,
}

/// A value of the Scope tab. Empty if it was never set, also for repositories that are
/// not in the dashboard, such as those on Forgejo or the command line. They have no tab.
pub(crate) fn stored<T: Default + DeserializeOwned>(raw: Option<&str>) -> Result<T> {
    match raw {
        None | Some("") => Ok(T::default()),
        Some(raw) => serde_json::from_str(raw).map_err(|_| "invalid stored value"),
    }
}

/// Maps merge key by key. Anything else is replaced.
pub(crate) fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, over) => *base = over,
    }
}

impl Settings {
    pub fn new(document: &Value, model: Model, publish: bool) -> Result<Self> {
        fn read<T: Default + for<'a> Deserialize<'a>>(section: &Value) -> Result<T> {
            if section.is_null() {
                return Ok(T::default());
            }
            T::deserialize(section).map_err(|_| "invalid filter, review or index settings")
        }
        let review: Review = read(&document["review"])?;
        let mut config: Config = read(document)?;
        Plan::prepare("", config.clone(), |_| 0)?;
        let mut index: Index = read(&document["index"])?;
        if !(1..=32).contains(&index.llm_concurrency) {
            return Err("index.llm_concurrency must be 1–32");
        }
        let slots = review.model_slots;
        let mut limit = review.max_concurrent_reviews;
        if slots > 20 {
            return Err("review.model_slots must be 0–20");
        }
        if slots > 0 {
            // Each may use all of them. `Slots` divides them.
            limit = slots;
            config.review.max_concurrent_chunks = slots;
            index.llm_concurrency = slots;
        }
        let minimum = match review.min_merge_confidence {
            0 => None,
            n => Some(Score::try_from(n).map_err(|_| "review.min_merge_confidence must be 0–5")?),
        };
        let wait = review.ci_wait_minutes.unwrap_or(15);
        if wait > 60 {
            return Err("review.ci_wait_minutes must be 0–60");
        }
        Ok(Self {
            config,
            policy: Policy::new(read(&document["filter"])?)?,
            model,
            index,
            slots,
            limit,
            on_sync: review.review_on_synchronize.unwrap_or(true),
            minimum,
            patience: Duration::from_secs(u64::from(wait) * 60),
            walkthrough: review.walkthrough.unwrap_or(publish || minimum.is_some()),
            pr_summary: review.pr_summary,
            auto_resolve: review.auto_resolve_conversations.unwrap_or(true),
            technologies: BTreeMap::new(),
            unscoped: None,
        })
    }

    /// The files to leave out. Fails if the repository's own are unknown, so that
    /// nothing reads a file an admin excluded.
    pub fn excluded(&self) -> Result<&[String]> {
        match self.unscoped {
            Some(reason) => Err(reason),
            None => Ok(&self.config.filter.exclude_patterns),
        }
    }

    /// Add what was set for one repository. Never keep the result for another one.
    pub fn narrow(&mut self, repo: &str, dashboard: &Dashboard) {
        let patterns = stored::<Vec<String>>(dashboard.excluded.as_deref())
            .and_then(|patterns| Scope::new(&patterns).map(|_| patterns));
        match patterns {
            Ok(patterns) => self.config.filter.exclude_patterns.extend(patterns),
            Err(_) => self.unscoped = Some("invalid stored exclusions"),
        }
        match stored(dashboard.technologies.as_deref()) {
            Ok(technologies) => self.technologies = technologies,
            Err(reason) => eprintln!("Mithrandiff detects all technologies of {repo}: {reason}"),
        }
    }

    /// The deployment's settings with the dashboard's on top. On the command line,
    /// its file and options are on top, as in Python.
    pub fn layered(
        mut document: Value,
        dashboard: &Dashboard,
        model: Model,
        publish: bool,
        local: Option<&Local>,
    ) -> Result<Self> {
        if let Some(raw) = dashboard.overrides.as_deref().filter(|s| !s.is_empty()) {
            let mut overrides: Value =
                serde_json::from_str(raw).map_err(|_| "invalid stored settings")?;
            // Credentials, endpoints and command permissions stay in the file.
            for section in ["filter", "review"] {
                if let Some(value) = overrides.get_mut(section) {
                    let (mut base, mut over) = (document[section].take(), value.take());
                    if local.is_some() && !base.is_null() {
                        std::mem::swap(&mut base, &mut over);
                    }
                    merge(&mut base, over);
                    document[section] = base;
                }
            }
        }
        let set = |value: &Option<String>| value.as_deref().unwrap_or_default().trim().to_owned();
        let model = model.with(
            &set(&dashboard.model),
            &set(&dashboard.security),
            &set(&dashboard.thinking),
        );
        let model = model.with_steps(&dashboard.steps);
        let model = model.with_indexing(&set(&dashboard.indexing), &set(&dashboard.temperature));
        let model = match local {
            Some(local) => model.with(&local.model, "", ""),
            None => model,
        };
        Self::new(&document, model, publish || local.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn maps_merge_and_lists_are_replaced() {
        let mut base = json!({"a":{"b":1,"c":[1,2]},"d":null});
        merge(&mut base, json!({"a":{"c":[3],"e":true},"d":{"f":1}}));
        assert_eq!(base, json!({"a":{"b":1,"c":[3],"e":true},"d":{"f":1}}));
    }
}
