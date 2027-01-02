//! The dashboard's pages and its accounts, on the same rows as Python.
use crate::{
    Result, Shared, admin, indexing, insights, installs, links, notices, pages, rules,
    store::{Store, User},
    vulnerabilities,
};
use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, FromRequest, Path, Request, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::{any, delete, get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr, SocketAddr},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

pub(crate) const COOKIE: &str = "mithrandiff_session";
/// From when the project was called Mira. Python's MCP command still sends it.
const OLD_COOKIE: &str = "mira_session";
const WEEK: u32 = 7 * 86400;
const ROUNDS: u32 = 600_000;
/// Checked when the user does not exist, so that this takes as long.
const NOBODY: &str = "pbkdf2$600000$00$00";

/// Before the hash of an old hash. Early Python versions stored a plain SHA-256.
const WRAPPED: &str = "sha256-";

/// Each password takes a CPU core for a moment, and anyone can try to sign in.
static HASHING: Semaphore = Semaphore::const_new(2);

/// Wrong passwords that one address may send within `PAUSE`.
const TRIES: u32 = 10;
const PAUSE: Duration = Duration::from_secs(15 * 60);
/// How many, and since when. By address and not by user, as anyone could lock out
/// the admin otherwise.
type Tries = HashMap<IpAddr, (u32, Instant)>;
static TRIED: LazyLock<Mutex<Tries>> = LazyLock::new(Mutex::default);

/// Whether this address may try another password. Counts it as wrong until it turns
/// out right, so that many at once count too.
fn may_try(tried: &mut Tries, from: IpAddr, now: Instant) -> bool {
    tried.retain(|_, (_, since)| now.duration_since(*since) < PAUSE);
    let (count, _) = tried.entry(from).or_insert((0, now));
    let may = *count < TRIES;
    *count += u32::from(may);
    may
}

/// Who sent a request, also behind a proxy. One IPv6 client has a whole /64.
/// shortcut: believes the header from any private address. Let admins name their
/// proxies if clients there cannot be trusted.
fn sender(peer: SocketAddr, headers: &HeaderMap) -> IpAddr {
    let peer = peer.ip().to_canonical();
    let near = match peer {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_loopback(),
    };
    // The proxy adds the last one. The client can make up those before it.
    let told = headers.get_all("x-forwarded-for").iter().next_back();
    let told = told.and_then(|v| v.to_str().ok()?.rsplit(',').next()?.trim().parse().ok());
    match told.filter(|_| near).unwrap_or(peer).to_canonical() {
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64).into(),
        ip => ip,
    }
}

pub(crate) type App = Arc<Shared>;
pub(crate) type Reply = std::result::Result<Response, Failure>;

/// Python uses `error` for accounts and `detail` elsewhere. The pages read both.
pub(crate) struct Failure(pub StatusCode, pub &'static str, pub String);

fn refuse<T>(status: StatusCode, message: &str) -> std::result::Result<T, Failure> {
    Err(Failure(status, "error", message.into()))
}

fn invalid<T>(message: &str) -> std::result::Result<T, Failure> {
    let status = StatusCode::UNPROCESSABLE_ENTITY;
    Err(Failure(status, "detail", message.into()))
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        (self.0, Json(json!({(self.1):self.2}))).into_response()
    }
}

impl From<&'static str> for Failure {
    fn from(reason: &'static str) -> Self {
        eprintln!("Mithrandiff dashboard request failed: {reason}");
        let status = StatusCode::INTERNAL_SERVER_ERROR;
        Self(status, "detail", "Internal server error".into())
    }
}

/// A JSON body. It needs the JSON content type, which a form on another site
/// cannot send.
pub(crate) struct Body<T>(pub T);

impl<S: Send + Sync, T> FromRequest<S> for Body<T>
where
    Json<T>: FromRequest<S, Rejection = JsonRejection>,
{
    type Rejection = Failure;
    async fn from_request(request: Request, state: &S) -> std::result::Result<Self, Failure> {
        match Json::from_request(request, state).await {
            Ok(Json(body)) => Ok(Self(body)),
            // The reason can quote the body, which may hold a password.
            Err(_) => invalid("Invalid request body"),
        }
    }
}

pub(crate) fn store(app: &App) -> Result<&Store> {
    app.store.as_ref().ok_or("missing database")
}

pub(crate) fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| "no random numbers")?;
    Ok(hex::encode(bytes))
}

fn derive(password: &str, salt: &[u8], rounds: u32) -> String {
    let mut key = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, rounds, &mut key);
    hex::encode(key)
}

fn matches(password: &str, stored: &str) -> bool {
    if let Some(stored) = stored.strip_prefix(WRAPPED) {
        let old = Sha256::digest(format!("mira_salt_v1:{password}"));
        return matches(&hex::encode(old), stored);
    }
    let parts: Vec<_> = stored.split('$').collect();
    let ["pbkdf2", rounds, salt, expected] = parts[..] else {
        return false;
    };
    let (Ok(rounds), Ok(salt)) = (rounds.parse(), hex::decode(salt)) else {
        return false;
    };
    let found = derive(password, &salt, rounds);
    found.as_bytes().ct_eq(expected.as_bytes()).into()
}

async fn compute<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    let _permit = HASHING.acquire().await.map_err(|_| "server is stopping")?;
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| "password check failed")
}

async fn set_password(store: &Store, user: i32, password: String) -> Result<()> {
    store.set_password(user, &hash(password).await?).await
}

async fn hash(password: String) -> Result<String> {
    let salt = random::<16>()?;
    compute(move || {
        let bytes = hex::decode(&salt).unwrap_or_default();
        format!(
            "pbkdf2${ROUNDS}${salt}${}",
            derive(&password, &bytes, ROUNDS)
        )
    })
    .await
}

/// Protects the old hashes of users who have not signed in since. Signing in
/// replaces them.
pub(crate) async fn wrap_old_hashes(store: &Store) -> Result<()> {
    for (user, old) in store.old_hashes().await? {
        let new = format!("{WRAPPED}{}", hash(old.clone()).await?);
        store.replace_hash(user, &old, &new).await?;
    }
    Ok(())
}

/// A database without an admin gets one.
pub(crate) async fn first_admin(store: &Store, password: Option<String>) -> Result<()> {
    if store.has_admin().await? {
        return Ok(());
    }
    let password = password
        .filter(|p| !p.is_empty())
        .ok_or("the database has no admin yet. Set ADMIN_PASSWORD to create one")?;
    store
        .create_user("admin", &hash(password).await?, true)
        .await?
        .ok_or("the user admin exists but is not an admin")?;
    eprintln!("Mithrandiff created the user admin with ADMIN_PASSWORD");
    Ok(())
}

/// The user, if this is their password. Limits how many wrong ones `from` can send.
async fn authenticate(
    store: &Store,
    from: IpAddr,
    name: &str,
    password: String,
) -> std::result::Result<Option<User>, Failure> {
    if !may_try(&mut TRIED.lock().unwrap(), from, Instant::now()) {
        let reason = "Too many wrong passwords. Try again in 15 minutes";
        return refuse(StatusCode::TOO_MANY_REQUESTS, reason);
    }
    let (user, stored) = match store.credentials(name).await? {
        Some((user, stored)) => (Some(user), stored),
        None => (None, NOBODY.into()),
    };
    let legacy = !stored.starts_with("pbkdf2$");
    let given = password.clone();
    let right = compute(move || matches(&given, &stored)).await?;
    let user = user.filter(|_| right);
    if user.is_some()
        && let Some((count, _)) = TRIED.lock().unwrap().get_mut(&from)
    {
        *count = count.saturating_sub(1);
    }
    if legacy && let Some(user) = &user {
        set_password(store, user.id, password).await?;
    }
    Ok(user)
}

fn token(headers: &HeaderMap) -> Option<&str> {
    let named = |name| {
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .find_map(|pair| pair.trim().strip_prefix(name)?.strip_prefix('='))
    };
    named(COOKIE).or_else(|| named(OLD_COOKIE))
}

/// Everything in the API but signing in needs a session.
async fn signed_in(State(app): State<App>, mut request: Request, next: Next) -> Reply {
    // Only `/mcp` sets this, after checking the key. HTTP cannot carry it.
    if request.extensions().get::<User>().is_some() {
        return Ok(next.run(request).await);
    }
    let Some(token) = token(request.headers()) else {
        return refuse(StatusCode::UNAUTHORIZED, "Not authenticated");
    };
    let Some(user) = store(&app)?.session(token).await? else {
        return refuse(StatusCode::UNAUTHORIZED, "Session expired");
    };
    request.extensions_mut().insert(user);
    Ok(next.run(request).await)
}

async fn admins(request: Request, next: Next) -> Reply {
    if request.extensions().get::<User>().is_some_and(|u| u.admin) {
        Ok(next.run(request).await)
    } else {
        refuse(StatusCode::FORBIDDEN, "Admin access required")
    }
}

pub(crate) fn done() -> Reply {
    Ok(Json(json!({"ok":true})).into_response())
}

#[derive(Deserialize)]
struct Login {
    username: String,
    password: String,
}

async fn login(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Body(body): Body<Login>,
) -> Reply {
    let store = store(&app)?;
    let from = sender(peer, &headers);
    let Some(user) = authenticate(store, from, &body.username, body.password).await? else {
        return refuse(StatusCode::UNAUTHORIZED, "Invalid credentials");
    };
    let token = random::<32>()?;
    store.sign_in(user.id, &token, WEEK).await?;
    // A proxy that ends HTTPS says so here. A client that lies about it only
    // affects its own cookie.
    let https = headers
        .get("x-forwarded-proto")
        .is_some_and(|v| v == "https");
    let secure = if https { "; Secure" } else { "" };
    let cookie =
        format!("{COOKIE}={token}; HttpOnly; Max-Age={WEEK}; Path=/; SameSite=lax{secure}");
    let user = json!({"id":user.id,"username":user.name,"is_admin":user.admin,"theme":user.theme});
    let body = Json(json!({"ok":true,"user":user}));
    Ok(([(header::SET_COOKIE, cookie)], body).into_response())
}

async fn logout(State(app): State<App>, headers: HeaderMap) -> Reply {
    if let Some(token) = token(&headers) {
        store(&app)?.sign_out(token).await?;
    }
    let cookie = format!("{COOKIE}=; Max-Age=0; Path=/; SameSite=lax");
    let body = Json(json!({"ok":true}));
    Ok(([(header::SET_COOKIE, cookie)], body).into_response())
}

fn profile(user: &User) -> Value {
    json!({"id":user.id,"username":user.name,"is_admin":user.admin,"theme":user.theme,
        "last_login_at":user.seen})
}

async fn me(Extension(user): Extension<User>) -> Json<Value> {
    Json(profile(&user))
}

#[derive(Deserialize)]
struct Theme {
    theme: String,
}

async fn theme(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Body(body): Body<Theme>,
) -> Reply {
    if !matches!(&*body.theme, "dark" | "light") {
        return refuse(StatusCode::BAD_REQUEST, "Theme must be 'dark' or 'light'");
    }
    store(&app)?.set_theme(user.id, &body.theme).await?;
    Ok(Json(json!({"ok":true,"theme":body.theme})).into_response())
}

#[derive(Deserialize)]
struct Change {
    current_password: String,
    new_password: String,
}

async fn change_password(
    State(app): State<App>,
    Extension(user): Extension<User>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Body(body): Body<Change>,
) -> Reply {
    if body.new_password.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, "New password cannot be empty");
    }
    let store = store(&app)?;
    if authenticate(
        store,
        sender(peer, &headers),
        &user.name,
        body.current_password,
    )
    .await?
    .is_none()
    {
        return refuse(StatusCode::BAD_REQUEST, "Current password is incorrect");
    }
    set_password(store, user.id, body.new_password).await?;
    // Sessions opened with the old password end, except the one in use.
    store.end_sessions(user.id, token(&headers)).await?;
    done()
}

async fn users(State(app): State<App>) -> Reply {
    let users = store(&app)?.users().await?;
    Ok(Json(users.iter().map(profile).collect::<Vec<_>>()).into_response())
}

#[derive(Deserialize)]
struct NewUser {
    username: String,
    password: String,
    #[serde(default)]
    is_admin: bool,
}

async fn create_user(State(app): State<App>, Body(body): Body<NewUser>) -> Reply {
    if body.username.is_empty() || body.password.is_empty() {
        return refuse(
            StatusCode::BAD_REQUEST,
            "Username and password are required",
        );
    }
    let hash = hash(body.password).await?;
    let created = store(&app)?
        .create_user(&body.username, &hash, body.is_admin)
        .await?;
    match created {
        Some(user) => Ok(Json(profile(&user)).into_response()),
        None => refuse(StatusCode::BAD_REQUEST, "Username already exists"),
    }
}

async fn delete_user(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(id): Path<i32>,
) -> Reply {
    if id == user.id {
        return refuse(StatusCode::BAD_REQUEST, "Cannot delete yourself");
    }
    store(&app)?.delete_user(id).await?;
    done()
}

#[derive(Deserialize)]
struct Reset {
    new_password: String,
}

async fn reset_password(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(id): Path<i32>,
    headers: HeaderMap,
    Body(body): Body<Reset>,
) -> Reply {
    if body.new_password.is_empty() {
        return refuse(StatusCode::BAD_REQUEST, "New password cannot be empty");
    }
    let store = store(&app)?;
    set_password(store, id, body.new_password).await?;
    // This is how an admin locks out whoever knows the old password.
    let keep = token(&headers).filter(|_| id == user.id);
    store.end_sessions(id, keep).await?;
    done()
}

async fn keys(State(app): State<App>, Extension(user): Extension<User>) -> Reply {
    let keys: Vec<_> = store(&app)?
        .keys(user.id)
        .await?
        .into_iter()
        .map(|(id, name, access, created, expires)| {
            json!({"id":id,"name":name,"access":access,"created_at":created,"expires_at":expires})
        })
        .collect();
    Ok(Json(keys).into_response())
}

#[derive(Deserialize)]
struct NewKey {
    name: String,
    #[serde(default)]
    access: Access,
    expires_in_days: Option<u32>,
    current_password: String,
}

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Access {
    #[default]
    ReadOnly,
    ReadWrite,
}

async fn create_key(
    State(app): State<App>,
    Extension(user): Extension<User>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Body(body): Body<NewKey>,
) -> Reply {
    if !(1..=80).contains(&body.name.chars().count())
        || body
            .expires_in_days
            .is_some_and(|d| !(1..=3650).contains(&d))
    {
        return invalid("Invalid name or expiry");
    }
    let fail = |status, reason: &str| Err(Failure(status, "detail", reason.into()));
    let name = body.name.trim();
    if name.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "A key name is required");
    }
    if body.access == Access::ReadWrite && !user.admin {
        return fail(StatusCode::FORBIDDEN, "Admin access required");
    }
    let store = store(&app)?;
    if authenticate(
        store,
        sender(peer, &headers),
        &user.name,
        body.current_password,
    )
    .await?
    .is_none()
    {
        return fail(StatusCode::FORBIDDEN, "Current password is incorrect");
    }
    let key = format!("mithrandiff_mcp_{}", random::<32>()?);
    let hash = hex::encode(Sha256::digest(&key));
    let access = match body.access {
        Access::ReadOnly => "read-only",
        Access::ReadWrite => "read-write",
    };
    store
        .create_key(
            user.id,
            &random::<12>()?,
            &hash,
            name,
            access,
            body.expires_in_days,
        )
        .await?;
    // This is the only time the key is shown.
    let headers = [(header::CACHE_CONTROL, "no-store")];
    Ok((StatusCode::CREATED, headers, Json(json!({"key":key}))).into_response())
}

async fn revoke_key(
    State(app): State<App>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Reply {
    if store(&app)?.revoke_key(user.id, &id).await? {
        done()
    } else {
        Err(Failure(
            StatusCode::NOT_FOUND,
            "detail",
            "Key not found".into(),
        ))
    }
}

async fn version(State(app): State<App>) -> Reply {
    let name = store(&app)?.setting("bot_name").await?;
    let name = name.filter(|s| !s.is_empty());
    let version = env!("CARGO_PKG_VERSION");
    let bot = name.as_ref().unwrap_or(&app.bot);
    Ok(Json(json!({"version":version,"bot_name":bot})).into_response())
}

async fn setup(State(app): State<App>) -> Reply {
    let store = store(&app)?;
    let complete = store.setting("setup_complete").await?.as_deref() == Some("true");
    let repos = store.repo_count().await?;
    Ok(Json(json!({"setup_complete":complete,"repo_count":repos})).into_response())
}

pub(crate) async fn missing() -> Failure {
    Failure(
        StatusCode::NOT_IMPLEMENTED,
        "detail",
        "Not available".into(),
    )
}

pub(crate) fn api(app: App) -> Router {
    let admins_only = Router::new()
        .route("/api/auth/users", get(users).post(create_user))
        .route("/api/auth/users/{id}", delete(delete_user))
        .route("/api/auth/users/{id}/password", post(reset_password))
        .merge(insights::routes())
        .merge(admin::routes())
        .merge(indexing::admin_routes())
        .merge(installs::admin_routes())
        .merge(notices::admin_routes())
        .route_layer(axum::middleware::from_fn(admins));
    Router::new()
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/me", get(me))
        .route("/api/auth/theme", put(theme))
        .route("/api/auth/change-password", post(change_password))
        .route("/api/auth/mcp-keys", get(keys).post(create_key))
        .route("/api/auth/mcp-keys/{id}", delete(revoke_key))
        .route("/api/version", get(version))
        .route("/api/setup/status", get(setup))
        .route("/api/{*rest}", any(missing))
        .merge(admins_only)
        .merge(admin::model_routes())
        .merge(rules::routes())
        .merge(pages::routes())
        .merge(indexing::routes())
        .merge(installs::routes())
        .merge(links::routes())
        .merge(vulnerabilities::routes())
        .route_layer(from_fn_with_state(app.clone(), signed_in))
        .route("/api/auth/login", post(login))
        .with_state(app)
}

/// The API and the pages that this adds.
pub(crate) fn with_pages(
    mut api: Router,
    without_mcp: bool,
    pages: impl FnOnce(Router) -> Router,
) -> Router {
    if without_mcp {
        // The pages must not answer in its place.
        api = api.route("/mcp", any(|| async { StatusCode::NOT_FOUND }));
    }
    pages(api)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_session_among_other_cookies() {
        let mut headers = HeaderMap::new();
        assert_eq!(token(&headers), None);
        headers.insert(
            header::COOKIE,
            "mithrandiff_session2=b; a=1".parse().unwrap(),
        );
        assert_eq!(token(&headers), None);
        headers.append(header::COOKIE, "x=y; mira_session=old".parse().unwrap());
        assert_eq!(token(&headers), Some("old"));
        headers.append(header::COOKIE, "mithrandiff_session=t=1".parse().unwrap());
        assert_eq!(token(&headers), Some("t=1"));
    }

    #[test]
    fn an_address_gets_a_few_wrong_passwords() {
        let (mut tried, now) = (Tries::new(), Instant::now());
        let [a, b] = ["192.0.2.1", "192.0.2.2"].map(|ip| ip.parse().unwrap());
        assert!((0..TRIES).all(|_| may_try(&mut tried, a, now)));
        assert!(!may_try(&mut tried, a, now));
        assert!(may_try(&mut tried, b, now));
        assert!(may_try(&mut tried, a, now + PAUSE));
        assert_eq!(tried.len(), 1);
    }

    #[test]
    fn finds_the_sender_behind_a_proxy() {
        for (peer, told, expected) in [
            ("192.0.2.1:1", "", "192.0.2.1"),
            ("192.0.2.1:1", "192.0.2.9", "192.0.2.1"),
            ("10.0.0.1:1", "", "10.0.0.1"),
            ("10.0.0.1:1", "odd", "10.0.0.1"),
            ("10.0.0.1:1", "192.0.2.8, 192.0.2.9", "192.0.2.9"),
            ("[::ffff:127.0.0.1]:1", "::ffff:192.0.2.9", "192.0.2.9"),
            ("[::1]:1", "2001:db8:1:2:3:4:5:6", "2001:db8:1:2::"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", told.parse().unwrap());
            let found = sender(peer.parse().unwrap(), &headers);
            assert_eq!(found.to_string(), expected, "{peer} {told}");
        }
    }

    #[test]
    fn damaged_hashes_never_match() {
        for stored in [
            "",
            "pbkdf2$1$00",
            "pbkdf2$x$00$",
            "pbkdf2$1$zz$",
            "pbkdf2$1$00$",
        ] {
            assert!(!matches("", stored), "{stored}");
        }
    }
}
