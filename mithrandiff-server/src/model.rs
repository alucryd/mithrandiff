//! OpenAI-compatible Chat Completions. No implicit network endpoint.
use crate::{
    Result,
    admin::{MODELS, temperature},
    base_url,
    github::Target,
    limited_body,
    progress::Usage,
    slots::Slots,
    stream,
    tools::Tools,
};
use futures_util::future::{Either, join, join_all, maybe_done, select};
use mithrandiff_core::confidence::Score;
use mithrandiff_core::review::{
    ChangedFile, Message, Outcome, Pass, Plan, diagram, review_object, tools as texts, verdict,
};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::pin::pin;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::{sync::Semaphore, time::timeout_at};

/// Output budget for one more try after a reply was cut off.
const RETRY_TOKENS: u32 = 16384;
/// Output budget if an endpoint refuses ours without naming a usable limit.
const FLOOR_TOKENS: u32 = 4096;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// As in Python.
const WALKTHROUGH_ATTEMPTS: u32 = 3;

/// Python's table of provider quirks, matched by endpoint.
// shortcut: ignores Python's variable for another table, and the table's key variables. Read
// the former if an operator needs their own table.
static PROVIDERS: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("providers.json")).expect("valid embedded providers")
});

/// How hard to think in the steps that can differ from the review. Empty means
/// unset.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Steps {
    #[serde(rename = "security_reasoning_effort")]
    pub security: Option<String>,
    #[serde(rename = "critique_reasoning_effort")]
    pub critique: Option<String>,
    #[serde(rename = "walkthrough_reasoning_effort")]
    pub walkthrough: Option<String>,
    #[serde(rename = "indexing_reasoning_effort")]
    pub indexing: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    base_url: String,
    model: String,
    review_model: Option<String>,
    security_model: Option<String>,
    indexing_model: Option<String>,
    /// A number, or "omit" for models that refuse one.
    indexing_temperature: Value,
    #[serde(skip)]
    omit_temperature: bool,
    fallback_model: Option<String>,
    prompt_caching: bool,
    review_reasoning_effort: Option<String>,
    /// These replace it for one step. The self-check and indexing do not think
    /// without one.
    #[serde(flatten)]
    steps: Steps,
    api_key_env: String,
    temperature: f64,
    max_tokens: u32,
    request_timeout: u64,
    max_retries: u32,
    retry_min_wait: u64,
    retry_max_wait: u64,
    provider: String,
    api_style: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            model: String::new(),
            review_model: None,
            security_model: None,
            indexing_model: None,
            indexing_temperature: json!(0.0),
            omit_temperature: false,
            fallback_model: None,
            prompt_caching: true,
            review_reasoning_effort: None,
            steps: Steps::default(),
            api_key_env: String::new(),
            temperature: 0.2,
            max_tokens: 16384,
            request_timeout: 120,
            max_retries: 3,
            retry_min_wait: 2,
            retry_max_wait: 30,
            provider: "openai".into(),
            api_style: "chat".into(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Model {
    settings: Settings,
    url: String,
    key: Option<String>,
    http: Client,
    provider: &'static Value,
    /// Models and efforts the endpoint refused, so each is only tried once.
    refused: Arc<Mutex<HashSet<(String, String)>>>,
    /// Models that refused "tools", a forced "tool_choice" or to "stream".
    lacks: Arc<Mutex<HashSet<(String, &'static str)>>>,
    /// Lower output budgets that endpoints asked for, by model.
    budgets: Arc<Mutex<HashMap<String, u32>>>,
    /// Models the endpoint offers and when we asked, for the dashboard.
    catalog: Arc<tokio::sync::Mutex<Option<(Instant, Catalog)>>>,
    pub slots: Arc<Slots>,
    /// Whether its requests go before those of others.
    urgent: bool,
    /// How much all of its reviews ask at once. Without it, each has its own limit.
    room: Option<Arc<Semaphore>>,
}

/// Names and labels, or nothing if the endpoint did not say.
type Catalog = Option<Arc<[(String, String)]>>;

/// Why a request failed. Only locally constructed reasons, never upstream text.
struct Refusal {
    reason: String,
    /// The endpoint refused the request itself, so another model will not help.
    definitive: bool,
    /// Reached the output limit again in the retry.
    cut_off: bool,
}

impl<T: Into<String>> From<T> for Refusal {
    fn from(reason: T) -> Self {
        Self {
            reason: reason.into(),
            definitive: false,
            cut_off: false,
        }
    }
}

/// The budget an endpoint's error names: its largest number below ours. An
/// error about the context names the whole window, so take off the prompt.
fn named_budget(error: &str, prompt: usize, current: u32) -> Option<u32> {
    let error = error.replace(',', "").to_lowercase();
    let mut limit = error
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter_map(|word| word.parse::<u32>().ok())
        .filter(|n| *n < current)
        .max()?;
    if error.contains("context") || error.contains("input") {
        limit = limit.saturating_sub(u32::try_from(prompt / 3).ok()?);
    }
    (limit >= FLOOR_TOKENS).then_some(limit)
}

/// A model request of the review without a usable reply.
pub(crate) struct Failure {
    pub stage: &'static str,
    /// Counted from one within the stage.
    pub chunk: usize,
    pub paths: Vec<String>,
    pub reason: String,
}

pub(crate) struct Report {
    pub outcome: Outcome,
    pub usage: Usage,
    pub errors: Vec<Value>,
    pub failures: Vec<Failure>,
    pub described: Description,
}

/// What the pull request does, and how safe the model thinks it is.
#[derive(Default)]
pub(crate) struct Description {
    pub summary: Option<String>,
    pub score: Option<Score>,
    pub label: String,
    pub reason: String,
    /// Checked, so that GitHub can show it.
    pub diagram: Option<String>,
    pub changes: Vec<ChangedFile>,
    /// Level, label and minutes, only for the command line.
    pub effort: Value,
}

/// One line, to stay inside the surrounding markup.
fn line(value: &Value) -> String {
    let text = value.as_str().unwrap_or_default();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    text.chars().take(500).collect()
}

fn changes(groups: &Value) -> Vec<ChangedFile> {
    let mut changes = vec![];
    for group in groups.as_array().into_iter().flatten() {
        let label = line(&group["label"]);
        for file in group["files"].as_array().into_iter().flatten() {
            let path = line(&file["path"]);
            if path.is_empty() {
                continue;
            }
            let kind = line(&file["change_type"]).to_uppercase();
            changes.push(ChangedFile {
                group: if label.is_empty() {
                    "General".into()
                } else {
                    label.clone()
                },
                path,
                kind: match &*kind {
                    "ADDED" | "DELETED" | "RENAMED" => kind,
                    _ => "MODIFIED".into(),
                },
                description: line(&file["description"]),
            });
        }
    }
    changes
}

impl Description {
    /// As Python's command line prints it.
    pub fn json(&self) -> Value {
        let Some(summary) = &self.summary else {
            return Value::Null;
        };
        let mut groups: Vec<(&str, Vec<Value>)> = vec![];
        for file in &self.changes {
            let entry = json!({"path":file.path,"change_type":file.kind.to_lowercase(),
                "description":file.description});
            match groups.iter_mut().find(|(label, _)| *label == file.group) {
                Some((_, files)) => files.push(entry),
                None => groups.push((&file.group, vec![entry])),
            }
        }
        let groups = groups
            .iter()
            .map(|(label, files)| json!({"label":label,"files":files}));
        json!({"summary":summary,"change_groups":groups.collect::<Vec<_>>(),
            "effort":self.effort,"sequence_diagram":self.diagram})
    }

    fn parse(content: &str) -> Self {
        let data = review_object(content).unwrap_or_default();
        let score = &data["confidence_score"];
        Self {
            summary: data["summary"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().take(2000).collect()),
            score: serde_json::from_value(score["score"].clone()).ok(),
            label: line(&score["label"]),
            reason: line(&score["reason"]),
            diagram: data["sequence_diagram"].as_str().and_then(diagram),
            changes: changes(&data["change_groups"]),
            effort: match &data["effort"] {
                Value::Object(effort) => json!({
                    "level":effort.get("level").and_then(Value::as_i64).unwrap_or(3),
                    "label":effort.get("label").map_or("Moderate".into(), line),
                    "minutes":effort.get("minutes").and_then(Value::as_i64).unwrap_or(15),
                }),
                _ => Value::Null,
            },
        }
    }
}

fn extend(body: &mut Value, extra: &Value) {
    for (key, value) in extra.as_object().into_iter().flatten() {
        body[key] = value.clone();
    }
}

fn stage(pass: Pass) -> &'static str {
    match pass {
        Pass::Review => "review",
        Pass::Security => "security",
        Pass::Quality => "quality",
        Pass::Dependency => "dependency",
    }
}

/// The JSON of a review, if this is one.
fn submission(raw: &str) -> Option<String> {
    review_object(raw)?["comments"]
        .is_array()
        .then(|| raw.to_owned())
}

/// What a tool was called with. Some servers send an object instead of text.
fn arguments(call: &Value) -> String {
    match &call["function"]["arguments"] {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Answers a review that the conversation continues after.
fn receipt(review: &str) -> String {
    let count = review_object(review).map_or(0, |r| r["comments"].as_array().map_or(0, Vec::len));
    format!("Recorded {count} comment(s). They will be posted after verification.")
}

/// The review in a message, submitted or written.
fn submitted(message: &Value) -> Option<String> {
    let calls = message["tool_calls"].as_array().into_iter().flatten();
    calls
        .filter(|call| call["function"]["name"] == "submit_review")
        .find_map(|call| submission(&arguments(call)))
        .or_else(|| submission(message["content"].as_str().unwrap_or_default()))
}

/// Which tool the model has to call next.
#[derive(Clone, Copy)]
enum Call {
    Any,
    /// Any, but not none. Naming the tool makes some servers take the others out of the
    /// prompt, and then nothing of the conversation is cached.
    Some,
    Submit,
}

impl Model {
    pub fn new(mut settings: Settings, http: Client) -> Result<Self> {
        if settings.provider != "openai" || settings.api_style != "chat" {
            return Err("this preview requires llm.provider=openai and llm.api_style=chat");
        }
        let url = format!("{}/chat/completions", base_url(&settings.base_url)?);
        // Without its own model, indexing uses the general one.
        if settings
            .indexing_model
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            settings.indexing_model = Some(settings.model.clone());
        }
        if let Some(model) = settings
            .review_model
            .take()
            .filter(|s| !s.trim().is_empty())
        {
            settings.model = model;
        }
        if settings.model.trim().is_empty() {
            return Err("set llm.model or llm.review_model");
        }
        if settings.request_timeout == 0
            || settings.max_retries == 0
            || settings.max_tokens == 0
            || !settings.temperature.is_finite()
            || temperature(&settings.indexing_temperature).is_none()
        {
            return Err("invalid model settings");
        }
        let key = if settings.api_key_env.is_empty() {
            None
        } else {
            Some(
                std::env::var(&settings.api_key_env)
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .ok_or("missing model API key")?,
            )
        };
        let endpoint = settings.base_url.trim_end_matches('/');
        let provider = PROVIDERS
            .as_object()
            .and_then(|all| all.values().find(|p| p["base_url"] == endpoint))
            .unwrap_or(&Value::Null);
        Ok(Self {
            settings,
            url,
            key,
            http,
            provider,
            refused: Arc::default(),
            lacks: Arc::default(),
            budgets: Arc::default(),
            catalog: Arc::default(),
            slots: Arc::default(),
            urgent: false,
            room: None,
        })
    }

    /// OpenRouter routes on the vendor in a model's name.
    pub fn is_openrouter(&self) -> bool {
        self.provider["model_prefix"] == "keep"
    }

    /// The endpoint's models. Asks again after an hour, or a minute if it failed.
    pub async fn catalog(&self) -> Catalog {
        let mut cached = self.catalog.lock().await;
        if let Some((asked, models)) = &*cached {
            let keep = if models.is_some() { 3600 } else { 60 };
            if asked.elapsed() < Duration::from_secs(keep) {
                return models.clone();
            }
        }
        let models = match self.list().await {
            Ok(models) => Some(models.into()),
            Err(reason) => {
                eprintln!("Mithrandiff could not list the models: {reason}");
                None
            }
        };
        *cached = Some((Instant::now(), models.clone()));
        models
    }

    async fn list(&self) -> Result<Vec<(String, String)>> {
        let url = format!("{}/models", self.settings.base_url.trim_end_matches('/'));
        let mut request = self.http.get(url).timeout(Duration::from_secs(10));
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|_| "request failed")?;
        if !response.status().is_success() {
            return Err("the endpoint refused");
        }
        let body = limited_body(response, 16 * 1024 * 1024).await?;
        let body: Value = serde_json::from_slice(&body).map_err(|_| "invalid reply")?;
        let models = body["data"].as_array().ok_or("invalid reply")?;
        // Reviews need tools. Only OpenRouter says which models have them.
        let usable = |m: &&Value| {
            let tools = m["supported_parameters"].as_array();
            !self.is_openrouter() || tools.is_some_and(|t| t.iter().any(|p| p == "tools"))
        };
        let models = models.iter().filter(usable).filter_map(|m| {
            let name = m["id"].as_str()?;
            let label = m["name"].as_str().filter(|s| !s.is_empty());
            Some((name.to_owned(), label.unwrap_or(name).to_owned()))
        });
        Ok(models.collect())
    }

    /// Apply the dashboard's choices. Empty means unset.
    pub fn with(mut self, name: &str, security: &str, effort: &str) -> Self {
        if !name.is_empty() {
            self.settings.model = name.into();
        }
        if !security.is_empty() {
            self.settings.security_model = Some(security.into());
        }
        if !effort.is_empty() {
            self.settings.review_reasoning_effort = Some(effort.into());
        }
        self
    }

    /// For answers, as somebody waits for them and they are short.
    pub fn urgent(mut self) -> Self {
        self.urgent = true;
        self
    }

    /// For reviews that belong together: they ask no more at once than one alone.
    pub fn together(mut self, requests: usize) -> Self {
        self.room = Some(Arc::new(Semaphore::new(requests)));
        self
    }

    /// Apply the dashboard's choices for single steps.
    pub fn with_steps(mut self, chosen: &Steps) -> Self {
        let steps = &mut self.settings.steps;
        for (step, chosen) in [
            (&mut steps.security, &chosen.security),
            (&mut steps.critique, &chosen.critique),
            (&mut steps.walkthrough, &chosen.walkthrough),
            (&mut steps.indexing, &chosen.indexing),
        ] {
            if chosen.as_deref().is_some_and(|s| !s.is_empty()) {
                step.clone_from(chosen);
            }
        }
        self
    }

    /// The same model for one step, which may think more or less.
    fn step(&self, effort: Option<&String>) -> Self {
        let mut model = self.clone();
        if let Some(effort) = effort.filter(|s| !s.is_empty()) {
            model.settings.review_reasoning_effort = Some(effort.clone());
        }
        model
    }

    pub fn with_indexing(mut self, name: &str, stored: &str) -> Self {
        if !name.is_empty() {
            self.settings.indexing_model = Some(name.into());
        }
        let stored = serde_json::from_str(stored).ok();
        if let Some(value) = stored.and_then(|value| temperature(&value)) {
            self.settings.indexing_temperature = value;
        }
        self
    }

    /// The model for the code index. It is only asked to think if the settings say
    /// so, and has room to describe several files.
    pub fn indexing(&self) -> Self {
        let mut model = self.clone();
        let settings = &mut model.settings;
        let name = settings.indexing_model.take();
        if let Some(name) = name.filter(|s| !s.trim().is_empty()) {
            settings.model = name;
        }
        let effort = settings.steps.indexing.take().filter(|s| !s.is_empty());
        settings.review_reasoning_effort = Some(effort.unwrap_or_else(|| "off".into()));
        settings.temperature = settings.indexing_temperature.as_f64().unwrap_or_default();
        settings.omit_temperature = settings.indexing_temperature == "omit";
        let known = MODELS.get(&settings.model);
        let most = known.and_then(|m| m["max_output_tokens"].as_u64());
        settings.max_tokens = match most {
            Some(n) => u32::try_from(n).unwrap_or(32768).min(32768),
            // It may think anyway, as some local models always do.
            None => settings.max_tokens.max(16384),
        };
        model
    }

    /// How hard to think. Defaults to medium, as in Python.
    fn effort(&self) -> Option<&str> {
        let effort = self.settings.review_reasoning_effort.as_deref();
        let effort = effort.filter(|s| !s.is_empty()).unwrap_or("medium");
        (effort != "off").then_some(effort)
    }

    /// The request without thinking, using the provider's switch if it has one.
    fn plain(&self, body: &Value) -> Value {
        let mut body = body.clone();
        // A refusal covers the switch too, unless it is a separate field.
        let model = &self.settings.model;
        if self.provider["reasoning_on_payload"].is_object()
            || !self.refused.lock().unwrap().iter().any(|(m, _)| m == model)
        {
            extend(&mut body, &self.provider["reasoning_off_payload"]);
        }
        body
    }

    fn thinking(&self, body: &Value, effort: &str) -> Value {
        let mut body = body.clone();
        let mapped = self.provider["reasoning_effort_map"][effort].as_str();
        body["reasoning_effort"] = json!(mapped.unwrap_or(effort));
        extend(&mut body, &self.provider["reasoning_on_payload"]);
        // Some models refuse a custom temperature while thinking.
        body.as_object_mut().unwrap().remove("temperature");
        body
    }

    pub fn name(&self) -> &str {
        &self.settings.model
    }

    pub fn fallback(&self) -> Option<&str> {
        let name = self.settings.fallback_model.as_deref();
        name.filter(|s| !s.trim().is_empty())
    }

    /// The name the endpoint knows. Like Python, drop the vendor in front of it
    /// unless the provider routes on that.
    fn api_name(&self) -> &str {
        let name = self.name();
        if self.provider["model_prefix"] == "keep" {
            // OpenRouter is the only such provider.
            name.strip_prefix("openrouter/").unwrap_or(name)
        } else {
            name.split_once('/').map_or(name, |(_, name)| name)
        }
    }

    fn budget_field(&self) -> &'static str {
        self.provider["max_tokens_field"]
            .as_str()
            .unwrap_or("max_tokens")
    }

    /// The most output this model accepts, as far as we know.
    fn budget_cap(&self) -> u32 {
        let budgets = self.budgets.lock().unwrap();
        budgets.get(self.name()).copied().unwrap_or(u32::MAX)
    }

    /// A smaller output budget if that is what the endpoint refused.
    fn lower_budget(&self, body: &Value, error: &str) -> Option<u32> {
        let text = error.to_lowercase();
        let about_budget = [
            "max_tokens",
            "max_completion_tokens",
            "context length",
            "output tokens",
        ];
        if !about_budget.iter().any(|s| text.contains(s)) {
            return None;
        }
        let current = body[self.budget_field()].as_u64()?.try_into().ok()?;
        let budget = named_budget(error, body.to_string().len(), current).unwrap_or(FLOOR_TOKENS);
        if budget >= current {
            return None;
        }
        let name = self.name().to_owned();
        self.budgets.lock().unwrap().insert(name, budget);
        Some(budget)
    }

    /// Whether to mark what is worth caching, as Anthropic's models need it.
    fn marks_cache(&self) -> bool {
        self.settings.prompt_caching
            && self.provider["prompt_caching"] == "anthropic"
            && self.api_name().to_lowercase().starts_with("anthropic/")
    }

    fn lacks(&self, what: &'static str) -> bool {
        let name = self.name().to_owned();
        self.lacks.lock().unwrap().contains(&(name, what))
    }

    /// The request without anything about thinking.
    fn body(&self, messages: &[Message], temperature: f64, json_mode: bool) -> Value {
        let mut body =
            json!({"model":self.api_name(),"messages":messages,"temperature":temperature});
        if self.settings.omit_temperature {
            body.as_object_mut().unwrap().remove("temperature");
        }
        body[self.budget_field()] = json!(self.settings.max_tokens.min(self.budget_cap()));
        if json_mode {
            body["response_format"] = json!({"type":"json_object"});
        }
        // Only a split prompt starts with a part
        // that is the same for every pull request.
        let split = messages.iter().filter(|m| m.role == "system").count() >= 2;
        if split
            && self.marks_cache()
            && let Some(first) = messages.iter().position(|m| m.role == "system")
        {
            body["messages"][first]["content"] = json!([{"type":"text",
                "text":messages[first].content,"cache_control":{"type":"ephemeral"}}]);
        }
        body
    }

    fn request(&self, body: &Value) -> RequestBuilder {
        let mut request = self
            .http
            .post(&self.url)
            .json(body)
            // `exchange` limits the silence. This ends a stream that never does.
            .timeout(DAY);
        if let Some(key) = &self.key {
            request = request.bearer_auth(key)
        }
        let headers = self.provider["extra_headers"].as_object();
        for (name, value) in headers.into_iter().flatten() {
            request = request.header(name, value.as_str().unwrap_or_default());
        }
        request
    }

    /// The model for the security pass, and the review model to fall back to if
    /// they differ. Neither uses the configured temperature.
    fn security(&self) -> (Self, Option<Self>) {
        let mut review = self.step(self.settings.steps.security.as_ref());
        review.settings.temperature = 0.0;
        let name = self.settings.security_model.as_deref().unwrap_or_default();
        if name.trim().is_empty() || name == self.name() {
            return (review, None);
        }
        let mut model = review.clone();
        model.settings.model = name.into();
        (model, Some(review))
    }

    /// `target` is where CI results come from.
    /// `gated` means that a review without a score fails its check.
    pub async fn review(
        &self,
        plan: Plan,
        tools: Option<&Tools<'_>>,
        // And how long to wait for its CI.
        target: Option<(&Target<'_>, Duration)>,
        walkthrough: bool,
        gated: bool,
        usage: Usage,
    ) -> Result<Report> {
        let prompt = if walkthrough && plan.requests().len() > 0 {
            Some(plan.walkthrough_messages()?)
        } else {
            None
        };
        let critic = plan.critic();
        let passes = plan.passes();
        let (security, fallback) = self.security();
        let guarded = tools.filter(|tools| tools.security);
        let reasons: Vec<OnceLock<String>> = passes.iter().map(|_| OnceLock::new()).collect();
        // For everything this review asks.
        let own = || Arc::new(Semaphore::new(plan.concurrency()));
        let room = self.room.clone().unwrap_or_else(own);
        // One for each pass that has started.
        let started = Semaphore::new(0);
        let count = passes.len() as u32;
        // It only needs the diff, so it does not wait for the findings. But it must not
        // delay them, so every pass gets its place first.
        let walkthrough = async {
            let Some(messages) = prompt else {
                return (Description::default(), None);
            };
            let _all = started.acquire_many(count).await;
            let _place = room.acquire().await;
            let usage = usage.open("walkthrough");
            let model = self.step(self.settings.steps.walkthrough.as_ref());
            let (found, error) = model.describe(messages, &usage, gated).await;
            if let Some(reason) = &error {
                usage.fail(reason);
            }
            (found, error)
        };
        let mut walkthrough = Box::pin(maybe_done(walkthrough));
        let passed = plan.execute(
            |index, messages| {
                let (failure, usage) = (&reasons[index], &usage);
                let pass = passes[index].0;
                let same = |passes: &[(Pass, _)]| passes.iter().filter(|p| p.0 == pass).count();
                let (part, parts) = (same(&passes[..=index]), same(&passes));
                let (security, fallback) = (&security, &fallback);
                let (room, started) = (&room, &started);
                async move {
                    let _place = room.acquire().await;
                    started.add_permits(1);
                    let usage = &usage.part(stage(pass), part, parts);
                    let reply = match (pass, fallback) {
                        (Pass::Review, _) => {
                            let again = tools.is_some_and(|t| t.second_look);
                            self.examine(messages, tools, again, usage).await
                        }
                        (Pass::Quality, _) => self.examine(messages, tools, false, usage).await,
                        (Pass::Dependency, _) => self.chunk(messages, usage, Some(0.0)).await,
                        (Pass::Security, None) => {
                            security.examine(messages, guarded, false, usage).await
                        }
                        (Pass::Security, Some(fallback)) => {
                            match security
                                .examine(messages.clone(), guarded, false, usage)
                                .await
                            {
                                Err(reason) => {
                                    usage.note(format!("Used the review model after: {reason}"));
                                    fallback.chunk(messages, usage, None).await
                                }
                                reply => reply,
                            }
                        }
                    };
                    match reply {
                        Ok(content) => Ok(Some(content)),
                        Err(reason) => {
                            usage.fail(&reason);
                            failure.get_or_init(|| reason);
                            Ok(None)
                        }
                    }
                }
            },
            None,
        );
        let mut outcome = match select(pin!(passed), walkthrough.as_mut()).await {
            Either::Left((outcome, _)) => outcome,
            Either::Right((_, passed)) => passed.await,
        }?;
        let mut failures = vec![];
        let mut previous = None;
        let mut chunk = 0;
        for ((pass, paths), reason) in passes.into_iter().zip(reasons) {
            chunk = if previous == Some(pass) { chunk + 1 } else { 1 };
            previous = Some(pass);
            if let Some(reason) = reason.into_inner() {
                failures.push(Failure {
                    stage: stage(pass),
                    chunk,
                    paths,
                    reason,
                });
            }
        }
        let mut errors: Vec<Value> = failures
            .iter()
            .map(|f| json!({"stage":f.stage,"chunk":f.chunk,"reason":f.reason}))
            .collect();
        let describes = outcome.failed_chunks < outcome.total_chunks;
        let check = async {
            // shortcut: also grades findings already open on GitHub, which are only
            // dropped later. Load the threads first if repeat reviews cost too much.
            let critic = critic.filter(|_| !outcome.comments.is_empty())?;
            let checks = match target {
                // shortcut: waits in its place among the running reviews, so others may
                // wait for this CI too. Give up the place if that hurts.
                Some((target, patience)) => {
                    let checks = target.final_checks(patience, &usage).await;
                    checks.unwrap_or_else(|reason| {
                        eprintln!("Mithrandiff self-check runs without CI results: {reason}");
                        vec![]
                    })
                }
                None => vec![],
            };
            let effort = self.settings.steps.critique.clone();
            let effort = effort.filter(|s| !s.is_empty()).unwrap_or("off".into());
            let mut model = self.step(Some(&effort));
            model.settings.temperature = 0.0;
            // A failed check says nothing about its findings, so they stay.
            let checked = if tools.is_some() && !model.lacks("tools") {
                let each = critic.conversations(&outcome.comments, &checks);
                let parts = each.len();
                if parts == 0 {
                    return None;
                }
                let grades = each.into_iter().enumerate().map(|(index, messages)| {
                    let (model, room, usage) = (&model, &room, &usage);
                    async move {
                        let _place = room.acquire().await;
                        let usage = &usage.part("self_critique", index + 1, parts);
                        let raw = model.examine(messages, tools, false, usage).await;
                        let grade = raw.and_then(|raw| verdict(&raw).ok_or("no grade".into()));
                        if let Err(reason) = &grade {
                            usage.fail(reason);
                        }
                        grade
                    }
                });
                critic.apply_each(join_all(grades).await, &mut outcome)
            } else {
                let messages = critic.messages(&outcome.comments, &checks)?;
                let _place = room.acquire().await;
                let usage = usage.open("self_critique");
                let reply = model.complete(messages, &usage, None, true).await;
                let checked =
                    reply.and_then(|s| critic.apply(&s, &mut outcome).map_err(Into::into));
                if let Err(reason) = &checked {
                    usage.fail(reason);
                }
                checked
            };
            let reason = checked.err()?;
            Some(json!({"stage":"self_critique","reason":reason}))
        };
        let mut described = Description::default();
        if describes {
            let (failed, ()) = join(check, walkthrough.as_mut()).await;
            errors.extend(failed);
            if let Some((found, error)) = walkthrough.as_mut().take_output() {
                described = found;
                errors.extend(error.map(|reason| json!({"stage":"walkthrough","reason":reason})));
            }
        } else {
            // A fully failed review needs none. The check may need its place.
            drop(walkthrough);
            errors.extend(check.await);
        }
        let kept = outcome.comments.iter().filter(|c| c.second_look).count();
        let dropped = outcome.dropped.iter();
        let dropped = dropped.filter(|d| d.comment.second_look).count();
        usage.second_look(kept + dropped, kept);
        Ok(Report {
            outcome,
            usage: usage.clone(),
            errors,
            failures,
            described,
        })
    }

    /// Models sometimes leave out a field, so ask again and say what is wrong.
    /// A missing score is only worth it if it fails the check. The last reply
    /// counts even if it is incomplete.
    async fn describe(
        &self,
        messages: Vec<Message>,
        usage: &Usage,
        gated: bool,
    ) -> (Description, Option<String>) {
        let mut wrong = None;
        for attempt in 1.. {
            let mut messages = messages.clone();
            if let Some(wrong) = wrong {
                messages.push(Message {
                    role: "user",
                    content: format!(
                        "The previous walkthrough response was invalid: {wrong}. Return the JSON object again with every field filled: a non-empty `summary` (2-4 sentences), `change_groups`, `confidence_score` and `effort`."
                    ),
                });
            }
            let content = match self.complete(messages, usage, None, true).await {
                Ok(content) => content,
                Err(reason) => return (Description::default(), Some(reason)),
            };
            let found = Description::parse(&content);
            let problem = if found.summary.is_none() {
                "missing summary"
            } else if found.score.is_none() {
                "missing or invalid score"
            } else {
                return (found, None);
            };
            if attempt == WALKTHROUGH_ATTEMPTS || (found.summary.is_some() && !gated) {
                return (found, Some(problem.into()));
            }
            wrong = Some(problem);
        }
        unreachable!()
    }

    /// Review with tools if there are any and the model can use them. Otherwise,
    /// or if the endpoint refuses, everything is in one request. `again` is for
    /// a second look, which needs the conversation with tools.
    pub async fn examine(
        &self,
        messages: Vec<Message>,
        tools: Option<&Tools<'_>>,
        again: bool,
        usage: &Usage,
    ) -> std::result::Result<String, String> {
        let prompt: usize = messages.iter().map(|m| m.content.chars().count()).sum();
        let room = tools.map_or(0, |tools| {
            let instructions = texts::instructions(tools.turns).len();
            let fixed = texts::definitions().to_string().len() + instructions;
            tools.room.saturating_sub(prompt + fixed)
        });
        if let Some(tools) = tools
            && room > 0
            && !self.lacks("tools")
        {
            let mut talk = messages.clone();
            let mut turns = vec![];
            let found = self.investigate(&mut talk, &mut turns, tools, room, again, usage);
            match found.await {
                Ok(review) if again => {
                    return Ok(self.look_again(&talk, turns, review, usage).await);
                }
                Ok(review) => return Ok(review),
                Err(refusal) if !refusal.definitive => return Err(refusal.reason),
                Err(refusal) => {
                    eprintln!(
                        "Mithrandiff reviews without tools, as the model failed with them: {}",
                        refusal.reason
                    );
                    usage.note(format!("Went on without tools after: {}", refusal.reason));
                }
            }
        }
        self.chunk(messages, usage, None).await
    }

    /// The model asks for files until it submits its review or runs out of turns.
    /// `room` is how many characters the conversation may still take. Unless it
    /// goes `on`, `turns` may end with calls that have no answer.
    async fn investigate(
        &self,
        messages: &mut [Message],
        turns: &mut Vec<Value>,
        tools: &Tools<'_>,
        mut room: usize,
        on: bool,
        usage: &Usage,
    ) -> std::result::Result<String, Refusal> {
        if let Some(first) = messages.first_mut() {
            first.content += &texts::instructions(tools.turns);
        }
        let mut left = texts::TOTAL;
        let mut answered = false;
        let mut spent = false;
        let mut limit = true;
        for _ in 0..tools.turns {
            let message = match self.turn(messages, turns, Call::Any, usage).await {
                Ok(message) => message,
                // A model that thinks until the limit would do so again.
                Err(refusal) if !answered || refusal.cut_off => return Err(refusal),
                // What it has seen is still worth a review.
                Err(_) => {
                    limit = false;
                    break;
                }
            };
            let content = message["content"].as_str().unwrap_or_default();
            let calls = message["tool_calls"].as_array().cloned();
            let calls = calls.unwrap_or_default();
            let mut turn = json!({"role":"assistant","content":content});
            // Some providers need their own reasoning back unchanged.
            for key in ["reasoning_content", "reasoning", "reasoning_details"] {
                if !matches!(&message[key], Value::Null) {
                    turn[key] = message[key].clone();
                }
            }
            if calls.is_empty() {
                // Some models write the review instead of submitting it.
                if let Some(review) = submission(content) {
                    turns.push(turn);
                    return Ok(review);
                }
                if !content.trim().is_empty() {
                    turns.push(turn);
                }
                limit = false;
                break;
            }
            turn["tool_calls"] = json!(calls);
            room = room.saturating_sub(turn.to_string().chars().count());
            turns.push(turn);
            let mut submitted = None;
            let name = |call: &Value| {
                let name = call["function"]["name"].as_str();
                name.unwrap_or_default().to_owned()
            };
            let alone = calls.iter().all(|call| name(call) == "submit_review");
            for call in &calls {
                let name = &*name(call);
                let raw = arguments(call);
                let answer = if name == "submit_review" {
                    match submission(&raw) {
                        Some(review) if !on && alone => return Ok(review),
                        // It has not seen the answers to its other calls yet.
                        Some(_) if !on => texts::EARLY.into(),
                        Some(review) => {
                            let receipt = receipt(&review);
                            submitted = Some(review);
                            receipt
                        }
                        None => {
                            "[error: the review was not valid JSON with a `comments` array]".into()
                        }
                    }
                } else if left.min(room) == 0 {
                    if !spent {
                        usage.note("No room left for more files and searches".into());
                    }
                    spent = true;
                    texts::SPENT.into()
                } else {
                    let args = serde_json::from_str(&raw).unwrap_or_default();
                    let answer = tools.run(name, &args).await;
                    usage.looked(name, &answer);
                    let fits = answer.chars().take(left.min(room)).collect::<String>();
                    left = left.saturating_sub(fits.chars().count());
                    room = room.saturating_sub(fits.chars().count());
                    answered = true;
                    fits
                };
                turns.push(
                    json!({"role":"tool","tool_call_id":call["id"].as_str().unwrap_or_default(),
                    "content":answer}),
                );
            }
            if let Some(review) = submitted {
                return Ok(review);
            }
        }
        if limit {
            usage.note("Took all steps it may take".into());
        }
        turns.push(json!({"role":"user","content":texts::submit(limit)}));
        for call in [Call::Some, Call::Submit] {
            let message = self.turn(messages, turns, call, usage).await?;
            if let Some(review) = submitted(&message) {
                let text = format!("Submitted review:\n{review}");
                turns.push(json!({"role":"assistant","content":text}));
                return Ok(review);
            }
            turns.push(json!({"role":"user","content":texts::PROSE}));
        }
        Err(Refusal {
            reason: "no review submitted".into(),
            definitive: true,
            cut_off: false,
        })
    }

    /// Models often notice a defect and hold it back as minor. Asking about it in
    /// the same conversation is cheaper than another review. If that fails, the
    /// review stands.
    async fn look_again(
        &self,
        messages: &[Message],
        mut turns: Vec<Value>,
        review: String,
        usage: &Usage,
    ) -> String {
        turns.push(json!({"role":"user","content":texts::second_look()}));
        let mut reply = self.turn(messages, &turns, Call::Some, usage).await;
        let others = |message: &Value| {
            let calls = message["tool_calls"].as_array();
            calls.is_some_and(|calls| !calls.is_empty()) && submitted(message).is_none()
        };
        if reply.as_ref().is_ok_and(others) {
            reply = self.turn(messages, &turns, Call::Submit, usage).await;
        }
        let more = match reply {
            Ok(message) => submitted(&message).and_then(|raw| review_object(&raw)),
            Err(refusal) => {
                eprintln!("Mithrandiff second look failed: {}", refusal.reason);
                usage.note(format!("The second look failed: {}", refusal.reason));
                None
            }
        };
        let more = more.and_then(|mut found| found["comments"].as_array_mut().map(std::mem::take));
        let Some(mut more) = more.filter(|found| !found.is_empty()) else {
            return review;
        };
        let Some(mut whole) = review_object(&review) else {
            return review;
        };
        for comment in more.iter_mut().filter_map(Value::as_object_mut) {
            comment.insert("second_look".into(), json!(true));
        }
        if let Some(comments) = whole["comments"].as_array_mut() {
            comments.extend(more);
        }
        whole.to_string()
    }

    /// The next message of a conversation, from the fallback model if needed.
    async fn turn(
        &self,
        messages: &[Message],
        turns: &[Value],
        call: Call,
        usage: &Usage,
    ) -> std::result::Result<Value, Refusal> {
        let first = match self.turn_once(messages, turns, call, usage).await {
            Err(refusal) if !refusal.definitive => refusal,
            reply => return reply,
        };
        let Some(name) = self.fallback() else {
            return Err(first);
        };
        eprintln!(
            "Mithrandiff model failed ({}), trying the fallback",
            first.reason
        );
        usage.note(format!("Used the fallback model after: {}", first.reason));
        let mut other = self.clone();
        other.settings.model = name.to_owned();
        let reply = other.turn_once(messages, turns, call, usage).await;
        reply.map_err(|e| Refusal {
            reason: format!("{}, fallback: {}", first.reason, e.reason),
            definitive: e.definitive,
            cut_off: first.cut_off || e.cut_off,
        })
    }

    async fn turn_once(
        &self,
        messages: &[Message],
        turns: &[Value],
        call: Call,
        usage: &Usage,
    ) -> std::result::Result<Value, Refusal> {
        let mut body = self.body(messages, self.settings.temperature, false);
        if let Some(all) = body["messages"].as_array_mut() {
            all.extend_from_slice(turns);
        }
        body["tools"] = texts::definitions().clone();
        body["tool_choice"] = match call {
            Call::Some if !self.lacks("tool_choice") => json!("required"),
            Call::Submit if !self.lacks("tool_choice") => {
                json!({"type":"function","function":{"name":"submit_review"}})
            }
            _ => json!("auto"),
        };
        if self.marks_cache() {
            body["cache_control"] = json!({"type":"ephemeral"});
        }
        self.exchange(body, true, usage).await
    }

    async fn chunk(
        &self,
        mut messages: Vec<Message>,
        usage: &Usage,
        temperature: Option<f64>,
    ) -> std::result::Result<String, String> {
        if let Some(first) = messages.first_mut() {
            const OUTPUT: &str = "Return a JSON object with summary and a comments array. Each comment needs path, line, severity, category, title, body, confidence (0 to 1), existing_code and optional end_line, suggestion and agent_prompt (how a coding agent can fix it). Add a key_issues array, empty if nothing is critical. Each key issue needs issue, path and line.";
            // The first system message is fixed text, with nothing from the PR.
            for tool in [
                "Use the `submit_review` tool to submit your findings. The tool schema defines the required structure.",
                "Use the `submit_review` tool.",
            ] {
                first.content = first.content.replacen(tool, OUTPUT, 1);
            }
        }
        self.checked(messages, usage, temperature, true, |content| {
            let parsed = review_object(content).ok_or("invalid structured output")?;
            if parsed["comments"].is_array() {
                Ok(())
            } else {
                Err("missing comments array")
            }
        })
        .await
    }

    /// Without a temperature this uses the review settings, including thinking.
    pub async fn complete(
        &self,
        messages: Vec<Message>,
        usage: &Usage,
        temperature: Option<f64>,
        json_mode: bool,
    ) -> std::result::Result<String, String> {
        self.checked(messages, usage, temperature, json_mode, |_| Ok(()))
            .await
    }

    /// Ask the fallback model if there is one and this one has no usable reply.
    async fn checked(
        &self,
        messages: Vec<Message>,
        usage: &Usage,
        temperature: Option<f64>,
        json_mode: bool,
        check: impl Fn(&str) -> Result<()>,
    ) -> std::result::Result<String, String> {
        let ask = async |model: &Self, messages| {
            let content = model.send(messages, usage, temperature, json_mode).await?;
            check(&content)?;
            Ok::<_, Refusal>(content)
        };
        let Some(name) = self.fallback() else {
            return ask(self, messages).await.map_err(|e| e.reason);
        };
        let first = match ask(self, messages.clone()).await {
            Err(refusal) if !refusal.definitive => refusal.reason,
            reply => return reply.map_err(|e| e.reason),
        };
        eprintln!("Mithrandiff model failed ({first}), trying the fallback");
        usage.note(format!("Used the fallback model after: {first}"));
        let mut other = self.clone();
        other.settings.model = name.to_owned();
        let reply = ask(&other, messages).await;
        reply.map_err(|e| format!("{first}, fallback: {}", e.reason))
    }

    async fn send(
        &self,
        mut messages: Vec<Message>,
        usage: &Usage,
        temperature: Option<f64>,
        json_mode: bool,
    ) -> std::result::Result<String, Refusal> {
        let settings = &self.settings;
        if json_mode
            && let Some(last) = messages.last_mut()
            && !last.content.to_lowercase().contains("json")
        {
            last.content
                .push_str("\n\nRespond with a JSON object only. No markdown fences, no prose.");
        }
        let temperature_used = temperature.unwrap_or(settings.temperature);
        let body = self.body(&messages, temperature_used, json_mode);
        let message = self.exchange(body, temperature.is_none(), usage).await?;
        let content = message["content"].as_str().ok_or("missing model content")?;
        if content.trim().is_empty() {
            return Err("empty model response".into());
        }
        Ok(content.to_owned())
    }

    /// Send a request until there is a reply, and return its message. `think` is
    /// whether the model may, if the settings allow it.
    async fn exchange(
        &self,
        mut base: Value,
        think: bool,
        usage: &Usage,
    ) -> std::result::Result<Value, Refusal> {
        let settings = &self.settings;
        let silence = Duration::from_secs(settings.request_timeout).min(DAY);
        if !self.lacks("stream") {
            base["stream"] = json!(true);
            base["stream_options"] = json!({"include_usage":true});
        }
        let field = self.budget_field();
        let key = |effort: &str| (settings.model.clone(), effort.to_owned());
        let mut effort = self
            .effort()
            .filter(|e| think && !self.refused.lock().unwrap().contains(&key(e)));
        let mut body = match effort {
            Some(effort) => self.thinking(&base, effort),
            None => self.plain(&base),
        };
        usage.using(self.name(), effort);
        let mut cut_off = false;
        let mut lowered = 0;
        let mut unstreamed = false;
        let mut attempt = 0;
        let mut wait = settings.retry_min_wait.min(settings.retry_max_wait);
        loop {
            // Before sending, as the timeout must not include the wait.
            let slot = self.slots.take(usage.operation(), self.urgent).await;
            usage.attempt();
            let mut delay = wait;
            let failure;
            let deadline = tokio::time::Instant::now() + silence;
            let sent = timeout_at(deadline, self.request(&body).send()).await;
            // The same request would most likely take as long again.
            match sent.map_err(|_| stream::TIMEOUT)? {
                Ok(response) if response.status().is_success() => {
                    let data = stream::read(response, deadline, silence).await?;
                    if !data["error"].is_null() {
                        // Too late for a status, so the error is in the reply.
                        let code = data["error"]["code"].as_u64().unwrap_or(500);
                        failure = format!("model error {code} in its reply");
                        if !matches!(code, 408 | 429 | 500..=503 | 505..=599) {
                            return Err(Refusal {
                                reason: failure,
                                definitive: (400..500).contains(&code),
                                cut_off: false,
                            });
                        }
                    } else {
                        let used = &data["usage"];
                        let number = |value: &Value| value.as_u64().unwrap_or(0);
                        let cached = number(&used["prompt_tokens_details"]["cached_tokens"]);
                        let thought =
                            number(&used["completion_tokens_details"]["reasoning_tokens"]);
                        let total = number(&used["completion_tokens"]);
                        usage.add(number(&used["prompt_tokens"]), total);
                        usage.detail(cached, thought);
                        let choice = &data["choices"][0];
                        let reason = choice["finish_reason"].as_str();
                        if reason == Some("length") && !cut_off {
                            // Thinking counts against the output budget. If it used
                            // nearly all of it, more room does not help.
                            let mostly = thought > 0
                                && thought.saturating_mul(10) >= total.saturating_mul(9);
                            let larger = RETRY_TOKENS.min(self.budget_cap());
                            let raise = body[field].as_u64() < Some(larger.into());
                            // Local servers rarely report how much was thinking.
                            let less = effort.is_some() && (!raise || mostly);
                            let how = match effort {
                                Some(effort) if less && effort != "low" => "less thinking",
                                _ if raise => "more room",
                                // Whether a model gets stuck is partly chance.
                                _ => "the same settings",
                            };
                            if less {
                                eprintln!(
                                    "Mithrandiff model reply was cut off, retrying with {how}"
                                );
                                // Not off, as the answer would be worse.
                                effort = Some("low");
                                body = self.thinking(&base, "low");
                                usage.using(self.name(), effort);
                            }
                            if raise {
                                // Also for a request that is built again later.
                                base[field] = json!(larger);
                                body[field] = json!(larger);
                            }
                            if less || raise {
                                cut_off = true;
                                usage.note(format!(
                                    "The output limit cut the reply off, asked again with {how}"
                                ));
                                continue;
                            }
                        }
                        if matches!(reason, Some("length" | "content_filter")) {
                            let filtered = reason == Some("content_filter");
                            let reason = if filtered {
                                "filtered model response"
                            } else {
                                "model response cut off by the output limit"
                            };
                            return Err(Refusal {
                                reason: reason.into(),
                                definitive: filtered,
                                cut_off: cut_off && !filtered,
                            });
                        }
                        return Ok(choice["message"].clone());
                    }
                }
                Ok(response) => {
                    let status = response.status();
                    failure = format!("model HTTP {}", status.as_u16());
                    let refusal = |reason| Refusal {
                        reason,
                        definitive: true,
                        cut_off: false,
                    };
                    let tools = !base["tools"].is_null();
                    if matches!(status.as_u16(), 400 | 422)
                        // How OpenRouter and others say that a model has no tools.
                        || (tools && status == StatusCode::NOT_FOUND)
                    {
                        let bytes = limited_body(response, 1024 * 1024);
                        let bytes = timeout_at(deadline, bytes).await;
                        let bytes = bytes.map_err(|_| stream::TIMEOUT)??;
                        let text = String::from_utf8_lossy(&bytes);
                        let lower = text.to_lowercase();
                        let lacks = |what| {
                            let name = self.name().to_owned();
                            self.lacks.lock().unwrap().insert((name, what));
                        };
                        if tools && base["tool_choice"] != "auto" && lower.contains("tool_choice") {
                            lacks("tool_choice");
                            base["tool_choice"] = json!("auto");
                            body["tool_choice"] = json!("auto");
                            continue;
                        }
                        if let Some(refused) = effort
                            && lower.contains("reasoning")
                        {
                            eprintln!(
                                "Mithrandiff model refused thinking mode, continuing without it"
                            );
                            self.refused.lock().unwrap().insert(key(refused));
                            effort = None;
                            usage.using(self.name(), None);
                            usage.note("The model refused this thinking level".into());
                            body = self.plain(&base);
                            continue;
                        }
                        // First the limit the error names, then the floor.
                        if lowered < 2
                            && let Some(budget) = self.lower_budget(&body, &text)
                        {
                            eprintln!(
                                "Mithrandiff model refused the output budget, using {budget} tokens"
                            );
                            lowered += 1;
                            base[field] = json!(budget);
                            body[field] = json!(budget);
                            continue;
                        }
                        // After the errors with a better answer.
                        let streaming = lower.replace("upstream", "").contains("stream");
                        if streaming && !base["stream"].is_null() {
                            eprintln!("Mithrandiff model refused to stream, continuing without it");
                            lacks("stream");
                            unstreamed = true;
                            for request in [&mut base, &mut body] {
                                let request = request.as_object_mut().unwrap();
                                request.remove("stream");
                                request.remove("stream_options");
                            }
                            continue;
                        }
                        if unstreamed && !streaming {
                            // It was about something else.
                            let name = self.name().to_owned();
                            self.lacks.lock().unwrap().remove(&(name, "stream"));
                        }
                        // Not if it is about the size of the conversation, or if
                        // the model already used tools in it.
                        let used = body["messages"].as_array().into_iter().flatten();
                        let used = used.into_iter().any(|m| m["role"] == "tool");
                        if tools && !used && lower.contains("tool") && !lower.contains("context") {
                            lacks("tools");
                        }
                        return Err(refusal(failure));
                    }
                    if !status.is_server_error()
                        && !matches!(
                            status,
                            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
                        )
                    {
                        return Err(refusal(failure));
                    }
                    // A proxy gave up waiting. As with our own timeout, the same request
                    // would most likely take as long again.
                    if status == StatusCode::GATEWAY_TIMEOUT {
                        return Err(failure.into());
                    }
                    if let Some(retry) = response
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        if retry > settings.retry_max_wait {
                            return Err(failure.into());
                        }
                        delay = delay.max(retry);
                    }
                }
                Err(error) if error.is_connect() => failure = "model connection failed".into(),
                Err(error) if error.is_timeout() => return Err(stream::TIMEOUT.into()),
                Err(_) => return Err("model request failed".into()),
            }
            drop(slot);
            attempt += 1;
            if attempt == settings.max_retries {
                return Err(failure.into());
            }
            usage.note(format!("Asked again after: {failure}"));
            tokio::time::sleep(Duration::from_secs(delay)).await;
            wait = wait.saturating_mul(2).min(settings.retry_max_wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(base_url: &str, effort: &str) -> Model {
        let settings = Settings {
            base_url: base_url.into(),
            model: "m".into(),
            ..Settings::default()
        };
        Model::new(settings, Client::new())
            .unwrap()
            .with("", "", effort)
    }

    #[test]
    fn thinking_follows_the_provider() {
        let base = json!({"temperature":0.2});
        let send = |url: &str, effort: &str| {
            let model = model(url, effort);
            match model.effort() {
                Some(effort) => model.thinking(&base, effort),
                None => model.plain(&base),
            }
        };
        let local = "http://localhost:1/v1";
        assert_eq!(send(local, ""), json!({"reasoning_effort":"medium"}));
        assert_eq!(send(local, "max"), json!({"reasoning_effort":"max"}));
        assert_eq!(send(local, "off"), base);
        let router = "https://openrouter.ai/api/v1/";
        assert_eq!(send(router, "max"), json!({"reasoning_effort":"xhigh"}));
        assert_eq!(
            send(router, "off"),
            json!({"temperature":0.2,"reasoning":{"enabled":false}})
        );
        assert_eq!(
            send("https://api.deepseek.com", "medium"),
            json!({"reasoning_effort":"high","thinking":{"type":"enabled"}})
        );
    }

    #[test]
    fn requests_follow_the_provider() {
        let message = |role| Message {
            role,
            content: "text".into(),
        };
        let messages = [message("system"), message("system"), message("user")];
        let send = |url: &str, name: &str| {
            let model = model(url, "").with(name, "", "");
            let request = model.request(&json!({})).build().unwrap();
            let title = request.headers().get("x-title").is_some();
            (model.body(&messages, 0.0, false), title)
        };
        let (body, title) = send(
            "https://openrouter.ai/api/v1",
            "openrouter/anthropic/claude",
        );
        assert_eq!(body["model"], "anthropic/claude");
        assert_eq!(body["max_tokens"], 16384);
        let marked = json!([{"type":"text","text":"text","cache_control":{"type":"ephemeral"}}]);
        assert_eq!(body["messages"][0]["content"], marked);
        assert_eq!(body["messages"][1]["content"], "text");
        assert!(title);

        let (body, title) = send("https://api.openai.com/v1", "openai/gpt");
        assert_eq!(body["model"], "gpt");
        assert_eq!(body["max_completion_tokens"], 16384);
        assert!(body.get("max_tokens").is_none() && !title);

        let (body, _) = send("http://localhost:1/v1", "anthropic/claude");
        assert_eq!(body["model"], "claude");
        assert_eq!(body["messages"][0]["content"], "text");
    }

    #[test]
    fn indexing_with_an_unknown_model_can_use_a_larger_budget() {
        for (configured, expected) in [(2048, 16384), (65536, 65536)] {
            let mut model = model("http://localhost:1/v1", "");
            model.settings.max_tokens = configured;
            assert_eq!(model.indexing().settings.max_tokens, expected);
        }
    }

    #[test]
    fn budget_errors_name_the_limit() {
        let named = |error| named_budget(error, 3000, 16384);
        assert_eq!(
            named("max_tokens 16384 is over 8,192 output tokens"),
            Some(8192)
        );
        assert_eq!(named("maximum context length is 10000"), Some(9000));
        assert_eq!(named("maximum context length is 4500"), None);
        assert_eq!(named("max_tokens is too large"), None);
    }

    #[test]
    fn a_refusal_covers_a_shared_switch() {
        for (url, expected) in [
            ("https://openrouter.ai/api/v1", json!({})),
            (
                "https://api.deepseek.com",
                json!({"thinking":{"type":"disabled"}}),
            ),
        ] {
            let model = model(url, "");
            let refused = ("m".into(), "medium".into());
            model.refused.lock().unwrap().insert(refused);
            assert_eq!(model.plain(&json!({})), expected);
        }
    }
}
