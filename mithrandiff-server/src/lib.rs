//! Server preview. Only an explicit command-line flag enables GitHub writes.
mod admin;
mod analysis;
mod bench;
mod command;
mod context;
mod dashboard;
mod db;
mod delivery;
mod dispatch;
mod fetch;
mod git;
mod github;
mod history;
mod index;
mod indexing;
mod insights;
mod installs;
mod learn;
mod links;
mod local;
mod mcp;
mod model;
mod notices;
mod pages;
mod progress;
mod push;
mod replies;
mod rescore;
mod resolve;
mod rules;
mod settings;
mod skips;
mod slots;
mod sqlite;
mod stats;
mod store;
mod stream;
mod tools;
#[cfg(feature = "ui")]
mod ui;
mod vulnerabilities;
mod walkthrough;
mod webhook;

pub use bench::{Case, Collect, collect, repeat};
pub use local::{Review, Source, review};
pub use mcp::{Login, mcp};

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};
use model::Model;
use reqwest::{Client, Url, redirect};
use serde::Deserialize;
use serde_json::{Value, json};
use settings::Settings;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot};
use tower_http::services::{ServeDir, ServeFile};

type Result<T> = std::result::Result<T, &'static str>;

#[derive(Default)]
pub struct Options {
    pub host: String,
    pub port: u16,
    pub config: PathBuf,
    pub app_id: Option<u64>,
    pub private_key: Option<String>,
    pub token: Option<String>,
    pub webhook_secret: String,
    pub bot_name: String,
    pub github_api_url: String,
    pub forgejo_api_url: Option<String>,
    pub osv_api_url: String,
    /// Seconds between vulnerability scans, or zero for none.
    pub scan_interval: u64,
    /// Internal hosts that outgoing webhooks may reach.
    pub webhook_hosts: Vec<String>,
    pub show_findings: bool,
    pub publish: bool,
    pub database_url: Option<String>,
    /// For the first admin of a new database.
    pub admin_password: Option<String>,
    /// The built dashboard. Without it only webhooks are served.
    pub ui_dist: Option<PathBuf>,
    /// Serves tools at `/mcp`. True if they may also change things.
    pub mcp: Option<bool>,
}

#[derive(Deserialize)]
struct Deployment {
    llm: model::Settings,
    #[serde(default)]
    commands: command::Access,
}

struct Shared {
    /// The deployment YAML and its model, before the dashboard's changes.
    document: Value,
    model: Model,
    /// The last usable settings, kept while the database is unavailable.
    current: Mutex<Settings>,
    /// The same for what was last read for each repository.
    known: Mutex<BTreeMap<String, settings::Dashboard>>,
    access: command::Access,
    bot: String,
    store: Option<store::Store>,
    /// Answers comments one at a time, so they add one model request at most.
    answering: Semaphore,
    /// Index runs take turns.
    indexing: Semaphore,
    jobs: indexing::Jobs,
    /// Analyses take turns too, as each can last hours.
    analyzing: Semaphore,
    analyses: indexing::Jobs,
    board: progress::Board,
    history: history::Queue,
    /// Work for the dispatcher.
    tx: mpsc::Sender<dispatch::Command>,
    /// Names and JSON data for open dashboards.
    events: broadcast::Sender<(&'static str, String)>,
    github: github::Github,
    osv: vulnerabilities::Osv,
    /// Repositories whose packages may have changed.
    scans: mpsc::UnboundedSender<String>,
    webhook_hosts: Vec<String>,
    show_findings: bool,
    publish: bool,
    /// Only set for a review from the command line.
    local: Option<local::Local>,
}

impl Shared {
    /// The settings in effect for a repository right now.
    async fn settings(&self, repo: &str) -> Settings {
        let last = || self.current.lock().unwrap().clone();
        let Some(store) = &self.store else {
            return last();
        };
        let loaded = store.dashboard(repo).await;
        let layered = loaded.as_ref().map_err(|reason| *reason);
        let layered = layered.and_then(|dashboard| {
            Settings::layered(
                self.document.clone(),
                dashboard,
                self.model.clone(),
                self.publish,
                self.local.as_ref(),
            )
        });
        let mut settings = match layered {
            Ok(settings) => {
                settings.model.slots.resize(settings.slots);
                *self.current.lock().unwrap() = settings.clone();
                settings
            }
            Err(reason) => {
                eprintln!(
                    "Mithrandiff dashboard settings not loaded, using the last known: {reason}"
                );
                last()
            }
        };
        let mut known = self.known.lock().unwrap();
        if let Ok(dashboard) = loaded {
            known.insert(repo.into(), dashboard);
        }
        let Some(dashboard) = known.get(repo) else {
            settings.unscoped = Some("excluded files of the repository not loaded");
            return settings;
        };
        if let Err(reason) = settings.policy.apply(repo, dashboard.branches.as_deref()) {
            eprintln!("Mithrandiff branch policy ignored for {repo}: {reason}");
        }
        settings.narrow(repo, dashboard);
        settings
    }

    fn is_self(&self, login: &str) -> bool {
        if self.github.is_forgejo() {
            login.eq_ignore_ascii_case(&self.bot)
                || self
                    .github
                    .viewer()
                    .is_some_and(|name| login.eq_ignore_ascii_case(name))
        } else {
            login.strip_suffix("[bot]") == Some(&self.bot)
        }
    }

    /// Handles that address the bot: the configured name and the App's slug.
    /// Text without a mention needs no lookup.
    async fn names(&self, text: &str) -> Vec<&str> {
        let mut names = vec![self.bot.as_str()];
        if text.contains('@')
            && let Some(slug) = self.github.slug().await
        {
            names.push(slug);
        }
        names
    }
}

fn base_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw).map_err(|_| "invalid API base URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid API base URL");
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

const TOO_LARGE: &str = "response too large";

async fn limited_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "response read failed")? {
        if chunk.len() > limit - bytes.len() {
            return Err(TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn client() -> Result<Client> {
    Client::builder()
        .user_agent("mithrandiff")
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "could not create HTTP client")
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|_| "could not start runtime")
}

pub fn serve(options: Options) -> Result<()> {
    runtime()?.block_on(listen(options))
}

/// Also returns the receivers of the dispatcher's work and of repositories to scan.
async fn prepare(
    options: Options,
    document: Value,
    local: Option<local::Local>,
) -> Result<(
    Arc<Shared>,
    mpsc::Receiver<dispatch::Command>,
    mpsc::UnboundedReceiver<String>,
)> {
    let deployment = Deployment::deserialize(&document).map_err(|_| "invalid deployment config")?;
    let http = client()?;
    let mut model = Model::new(deployment.llm, http.clone())?;
    if let Some(local) = &local {
        model = model.with(&local.model, "", "");
    }
    let settings = Settings::new(&document, model.clone(), options.publish || local.is_some())?;
    settings.model.slots.resize(settings.slots);
    let github = if let Some(api) = &options.forgejo_api_url {
        if options.app_id.is_some() || options.private_key.is_some() {
            return Err("Forgejo requires a token and cannot use GitHub App credentials");
        }
        github::Github::forgejo(http.clone(), api, options.token)?
    } else {
        github::Github::new(
            http.clone(),
            &options.github_api_url,
            options.app_id,
            options.private_key,
            options.token,
        )?
    };
    let mut store =
        store::Store::configured(options.database_url.as_deref(), local.is_none()).await?;
    if let Some(store) = &mut store {
        store.platform = github.platform;
    }
    if local.is_none()
        && let Some(store) = &store
    {
        store.migrate().await?;
        dashboard::wrap_old_hashes(store).await?;
        // A webhook-only SQLite server can start without dashboard credentials.
        if matches!(store.pool, db::Pool::Pg(_))
            || options.admin_password.is_some()
            || options.mcp.is_some()
            || cfg!(feature = "ui")
            || options
                .ui_dist
                .as_ref()
                .is_some_and(|p| !p.as_os_str().is_empty())
        {
            dashboard::first_admin(store, options.admin_password).await?;
        }
    }
    let (tx, rx) = mpsc::channel(256);
    let (scans, indexed) = mpsc::unbounded_channel();
    let shared = Arc::new(Shared {
        scans,
        store,
        answering: Semaphore::new(1),
        indexing: Semaphore::new(1),
        jobs: indexing::Jobs::default(),
        analyzing: Semaphore::new(1),
        analyses: indexing::Jobs::default(),
        board: progress::Board::default(),
        history: history::Queue::default(),
        tx,
        events: broadcast::channel(100).0,
        document,
        model,
        current: Mutex::new(settings),
        known: Mutex::default(),
        publish: options.publish,
        osv: vulnerabilities::Osv::new(http.clone(), &options.osv_api_url)?,
        github,
        access: deployment.commands,
        bot: options.bot_name,
        webhook_hosts: options
            .webhook_hosts
            .iter()
            .map(|host| host.trim().to_lowercase())
            .collect(),
        show_findings: options.show_findings,
        local,
    });
    Ok((shared, rx, indexed))
}

async fn listen(mut options: Options) -> Result<()> {
    if options.webhook_secret.trim().is_empty() {
        return Err("empty webhook secret");
    }
    let yaml = std::fs::read(&options.config).map_err(|_| "could not read deployment config")?;
    let document = yaml_serde::from_slice(&yaml).map_err(|_| "invalid deployment config")?;
    let secret = std::mem::take(&mut options.webhook_secret);
    let host = std::mem::take(&mut options.host);
    let pages = options
        .ui_dist
        .clone()
        .filter(|p| !p.as_os_str().is_empty());
    if let Some(pages) = &pages
        && !pages.join("index.html").is_file()
    {
        return Err("MITHRANDIFF_UI_DIST has no index.html");
    }
    let (port, mcp) = (options.port, options.mcp);
    let (publish, scan_interval) = (options.publish, options.scan_interval);
    let (shared, rx, indexed) = prepare(options, document, None).await?;
    let endpoint = webhook::Endpoint {
        shared: shared.clone(),
        secret: secret.into(),
    };
    let mut app = Router::new()
        .route("/health", get(|| async { Json(json!({"status":"ok"})) }))
        .route("/webhook", post(webhook::receive))
        .route(
            if shared.github.is_forgejo() {
                "/forgejo/webhook"
            } else {
                "/github/webhook"
            },
            post(webhook::receive),
        )
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .with_state(endpoint);
    let api = dashboard::api(shared.clone());
    if let Some(writes) = mcp {
        app = app.merge(mcp::routes(shared.clone(), api.clone(), writes));
    }
    if let Some(pages) = pages {
        app = app.merge(dashboard::with_pages(api, mcp.is_none(), |api| {
            // Other paths are pages that the browser draws itself.
            let index = ServeFile::new(pages.join("index.html"));
            api.fallback_service(ServeDir::new(pages).fallback(index))
        }));
    } else {
        #[cfg(feature = "ui")]
        if shared.store.is_some() {
            app = app.merge(dashboard::with_pages(api, mcp.is_none(), ui::serve));
        }
    }
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .map_err(|_| "cannot bind server")?;
    eprintln!(
        "Mithrandiff {} listening on {}",
        if publish { "publishing" } else { "read-only" },
        listener
            .local_addr()
            .map_err(|_| "invalid listen address")?
    );
    if publish && scan_interval > 0 {
        let every = Duration::from_secs(scan_interval);
        tokio::spawn(vulnerabilities::watch(shared.clone(), indexed, every));
    }
    if publish {
        tokio::spawn(history::watch(shared.clone()));
        if shared.store.is_some()
            && (shared.github.needs_installation() || shared.github.is_forgejo())
        {
            // The queue is still empty.
            let started = dispatch::Command::Installed(installs::Change::Started);
            let _ = shared.tx.try_send(started);
        }
    }
    let (stop, shutdown) = oneshot::channel();
    let dispatcher = tokio::spawn(dispatch::serve(shared, rx, shutdown));
    // Cancel reviews as soon as shutdown starts. Waiting for HTTP to drain first
    // would let one stalled client keep checks open until the process is killed.
    // Signing in needs the address of the client.
    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        shutdown_signal().await;
        let _ = stop.send(());
    });
    let server = tokio::spawn(server.into_future());
    dispatcher.await.map_err(|_| "review dispatcher failed")?;
    match tokio::time::timeout(Duration::from_secs(2), server).await {
        Ok(Ok(Ok(()))) | Err(_) => Ok(()),
        _ => Err("HTTP server failed"),
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! { _=term.recv()=>{}, _=tokio::signal::ctrl_c()=>{} }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
