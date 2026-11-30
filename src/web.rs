//! Self-hosted, same-origin chat UI. All API calls require a custom header;
//! browsers cannot submit it cross-origin without a preflight (no CORS allowed).
use crate::{config::WebConfig, BotContext};
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rand::{rngs::OsRng, RngCore};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, Semaphore};

type Error = (StatusCode, Json<Value>);
type Result<T> = std::result::Result<T, Error>;
const SESSION_TTL: Duration = Duration::from_secs(8 * 3600);
#[cfg(test)]
const UPLOAD_LIMIT: usize = 16 * 1024 * 1024;

fn err(status: StatusCode, message: &str) -> Error {
    (status, Json(json!({"error": message})))
}
fn bad(message: &str) -> Error {
    err(StatusCode::BAD_REQUEST, message)
}
fn upstream(_: impl std::fmt::Display) -> Error {
    err(
        StatusCode::BAD_GATEWAY,
        "上游服务操作失败，请检查 OpenList / PanSou 的连接、权限和任务状态。",
    )
}

pub fn validate_config(
    config: &WebConfig,
) -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if config.username.trim().is_empty() {
        return Err("web.username cannot be empty".into());
    }
    if config.password.is_some() != config.password_hash.is_empty() {
        return Err("Configure exactly one of web.password or web.password_hash".into());
    }
    if let Some(password) = &config.password {
        if password.is_empty() || password.len() > 1024 {
            return Err("web.password must contain 1–1024 bytes".into());
        }
    }
    for hash in std::iter::once(&config.password_hash)
        .filter(|hash| !hash.is_empty())
        .chain(config.secondary_password_hash.iter())
    {
        let parsed =
            PasswordHash::new(hash).map_err(|_| "Invalid web password hash; use hash-password")?;
        if parsed.algorithm.as_str() != "argon2id" || parsed.hash.is_none() || parsed.salt.is_none()
        {
            return Err(
                "Web passwords must be Argon2id hashes generated with hash-password".into(),
            );
        }
    }
    config.bind.parse::<SocketAddr>()?;
    if config
        .trusted_proxy_ip
        .is_some_and(|ip| ip.is_unspecified() || ip.is_loopback() || ip.is_multicast())
    {
        return Err("web.trusted_proxy_ip must be a specific non-loopback address".into());
    }
    if config
        .task_ids_file
        .as_ref()
        .is_some_and(|path| !path.is_absolute())
    {
        return Err("web.task_ids_file must be an absolute path".into());
    }
    Ok(())
}

pub fn hash_password_command() -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>>
{
    let password = rpassword::prompt_password("密码（至少 12 字符）: ")?;
    if password.chars().count() < 12 || password.len() > 1024 {
        return Err("Password must be 12–1024 characters/bytes".into());
    }
    let confirm = rpassword::prompt_password("再次输入: ")?;
    if password != confirm {
        return Err("Passwords do not match".into());
    }
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| e.to_string())?;
    println!("{}", hash);
    Ok(())
}

struct Session {
    expires: Instant,
}
struct Attempt {
    since: Instant,
    count: u32,
}
struct WebState {
    ctx: Arc<BotContext>,
    config: WebConfig,
    sessions: Mutex<HashMap<String, Session>>,
    task_ids: Mutex<Vec<TaskRef>>,
    task_ids_file: Option<std::path::PathBuf>,
    attempts: Mutex<HashMap<IpAddr, Attempt>>,
    hashing: Arc<Semaphore>,
    operations: Semaphore,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct TaskRef {
    account: String,
    id: String,
    #[serde(default)]
    media_type_label: Option<String>,
    #[serde(default)]
    keyword: Option<String>,
    #[serde(default)]
    resource_title: Option<String>,
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    target_path: Option<String>,
    #[serde(default)]
    submitted_at: Option<u64>,
    #[serde(default)]
    verification: Option<TaskVerification>,
}

struct TaskMetadata {
    media_type_label: String,
    keyword: Option<String>,
    resource_title: Option<String>,
    destination: String,
    target_path: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct TaskVerification {
    checked_at: u64,
    complete: bool,
    truncated: bool,
    items: Vec<ObservedFile>,
    error: Option<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct ObservedFile {
    path: String,
    name: String,
    size: i64,
    is_dir: bool,
    modified: Option<String>,
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

async fn inspect_task_directory(
    client: &crate::api::openlist::OpenListClient,
    target_path: &str,
) -> TaskVerification {
    const MAX_DIRECTORIES: usize = 6;
    const MAX_ITEMS: usize = 20;
    const PAGE_SIZE: usize = 20;

    let mut pending = vec![(target_path.to_owned(), 0usize)];
    let mut cursor = 0;
    let mut items = Vec::new();
    let mut truncated = false;
    let mut failure = false;

    while cursor < pending.len() {
        if cursor >= MAX_DIRECTORIES {
            truncated = true;
            break;
        }
        let (path, depth) = pending[cursor].clone();
        cursor += 1;
        let (entries, page_complete) = match client.fs_list_refresh_page(&path, PAGE_SIZE).await {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!("task target directory check failed: {error}");
                failure = true;
                break;
            }
        };
        if !page_complete {
            truncated = true;
        }

        for entry in entries {
            if items.len() >= MAX_ITEMS {
                truncated = true;
                break;
            }
            if valid_name(&entry.name).is_err() {
                truncated = true;
                continue;
            }
            let entry_path = format!("{}/{}", path.trim_end_matches('/'), entry.name);
            if entry_path.len() > 512 {
                truncated = true;
                continue;
            }
            if entry.is_dir {
                if depth == 0 && pending.len() < MAX_DIRECTORIES {
                    pending.push((entry_path.clone(), depth + 1));
                } else {
                    truncated = true;
                }
            }
            items.push(ObservedFile {
                path: entry_path,
                name: entry.name,
                size: entry.size,
                is_dir: entry.is_dir,
                modified: entry.modified,
            });
        }
        if truncated {
            break;
        }
    }

    TaskVerification {
        checked_at: unix_timestamp(),
        complete: !failure && !truncated,
        truncated,
        items,
        error: failure.then(|| "目标目录读取失败，请检查 OpenList 账号权限和目录路径。".into()),
    }
}

fn routes(state: Arc<WebState>) -> Router {
    Router::new()
        .route("/", get(|| async { Html(include_str!("web/index.html")) }))
        .route(
            "/app.css",
            get(|| async {
                (
                    [("content-type", "text/css; charset=utf-8")],
                    include_str!("web/app.css"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                (
                    [("content-type", "text/javascript; charset=utf-8")],
                    include_str!("web/app.js"),
                )
            }),
        )
        .route("/api/login", post(login))
        .route("/api/session", post(session))
        .route("/api/logout", post(logout))
        .route("/api/action", post(action))
        .layer(DefaultBodyLimit::max(32 * 1024))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            authenticate_request,
        ))
        .layer(middleware::from_fn(security_headers))
        .with_state(state)
}

// Authenticate before collecting JSON or upload bodies.
async fn authenticate_request(
    State(state): State<Arc<WebState>>,
    request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if path.starts_with("/api/") && path != "/api/login" && path != "/api/logout" {
        let peer = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        let Some(peer) = peer else {
            return err(StatusCode::FORBIDDEN, "无法确认连接来源").into_response();
        };
        if let Err(error) = state.authorize(request.headers(), peer).await {
            return error.into_response();
        }
    }
    next.run(request).await
}

#[cfg(test)]
mod tests;

pub async fn start(
    ctx: Arc<BotContext>,
) -> std::result::Result<
    Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    Box<dyn std::error::Error + Send + Sync>,
> {
    let config = match ctx.config.read().await.web.clone() {
        Some(c) => c,
        None => return Ok(None),
    };
    validate_config(&config)?;
    let task_ids = if let Some(path) = &config.task_ids_file {
        match tokio::fs::read_to_string(path).await {
            Ok(contents) => {
                let mut ids = contents
                    .lines()
                    .filter_map(|line| {
                        if let Ok(task) = serde_json::from_str::<TaskRef>(line) {
                            return (!task.id.is_empty()
                                && task.id.len() <= 256
                                && !task.id.chars().any(char::is_control))
                            .then_some(task);
                        }
                        (!line.is_empty()
                            && line.len() <= 256
                            && !line.chars().any(char::is_control))
                        .then(|| TaskRef {
                            account: "inbox".into(),
                            id: line.into(),
                            media_type_label: None,
                            keyword: None,
                            resource_title: None,
                            destination: None,
                            target_path: None,
                            submitted_at: None,
                            verification: None,
                        })
                    })
                    .rev()
                    .take(100)
                    .collect::<Vec<_>>();
                ids.reverse();
                ids
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        }
    } else {
        Vec::new()
    };
    let task_ids_file = config.task_ids_file.clone();
    let listener = tokio::net::TcpListener::bind(&config.bind).await?;
    tracing::info!("Web chat listening on {}", listener.local_addr()?);
    let state = Arc::new(WebState {
        ctx,
        config,
        sessions: Mutex::new(HashMap::new()),
        task_ids: Mutex::new(task_ids),
        task_ids_file,
        attempts: Mutex::new(HashMap::new()),
        hashing: Arc::new(Semaphore::new(2)),
        operations: Semaphore::new(16),
    });
    Ok(Some(tokio::spawn(async move {
        axum::serve(
            listener,
            routes(state).into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    })))
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    for (key, value) in [
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"),
    ] { response.headers_mut().insert(key, HeaderValue::from_static(value)); }
    response
}

fn check_header(headers: &HeaderMap) -> Result<()> {
    if headers.get("x-openlist-web").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(err(StatusCode::FORBIDDEN, "请求来源验证失败"));
    }
    if headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("cross-site") {
        return Err(err(StatusCode::FORBIDDEN, "不允许跨站请求"));
    }
    Ok(())
}

fn token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("cookie")?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|part| part.trim().strip_prefix("openlist_session="))
}

fn cookie(config: &WebConfig, value: &str, age: u64) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "openlist_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
        value,
        age,
        if config.cookie_secure { "; Secure" } else { "" }
    ))
    .unwrap()
}

impl WebState {
    fn trusted_proxy_identity(&self, headers: &HeaderMap, peer: IpAddr) -> Option<String> {
        if self.config.trusted_proxy_ip != Some(peer) {
            return None;
        }
        let email = headers.get("x-forwarded-email")?.to_str().ok()?.trim();
        if email.is_empty()
            || email.len() > 254
            || !email.contains('@')
            || email.chars().any(char::is_control)
        {
            return None;
        }
        Some(email.to_owned())
    }

    async fn authorize(&self, headers: &HeaderMap, peer: IpAddr) -> Result<Option<String>> {
        check_header(headers)?;
        if let Some(identity) = self.trusted_proxy_identity(headers, peer) {
            return Ok(Some(identity));
        }
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, s| s.expires > Instant::now());
        if !token(headers)
            .map(|t| sessions.contains_key(t))
            .unwrap_or(false)
        {
            return Err(err(
                StatusCode::UNAUTHORIZED,
                "请先登录，或重新登录已过期的会话",
            ));
        }
        Ok(None)
    }

    async fn throttle(&self, ip: IpAddr) -> Result<()> {
        let mut attempts = self.attempts.lock().await;
        attempts.retain(|_, a| a.since.elapsed() < Duration::from_secs(60));
        if attempts.len() >= 1024 && !attempts.contains_key(&ip) {
            return Err(err(
                StatusCode::TOO_MANY_REQUESTS,
                "请求过多，请一分钟后重试",
            ));
        }
        let entry = attempts.entry(ip).or_insert(Attempt {
            since: Instant::now(),
            count: 0,
        });
        entry.count += 1;
        if entry.count > 10 {
            return Err(err(
                StatusCode::TOO_MANY_REQUESTS,
                "验证过于频繁，请一分钟后重试",
            ));
        }
        Ok(())
    }

    async fn verify(&self, hash: String, password: String) -> Result<bool> {
        if password.len() > 1024 {
            return Err(bad("密码过长"));
        }
        let permit = self.hashing.clone().try_acquire_owned().map_err(|_| {
            err(
                StatusCode::TOO_MANY_REQUESTS,
                "正在验证其他请求，请稍后重试",
            )
        })?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            PasswordHash::new(&hash)
                .map(|h| {
                    Argon2::default()
                        .verify_password(password.as_bytes(), &h)
                        .is_ok()
                })
                .unwrap_or(false)
        })
        .await
        .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "密码验证失败"))
    }

    async fn secondary(&self, ip: IpAddr, password: Option<String>) -> Result<()> {
        if let Some(hash) = &self.config.secondary_password_hash {
            let password =
                password.ok_or_else(|| err(StatusCode::FORBIDDEN, "此操作需要二级密码"))?;
            self.throttle(ip).await?;
            if !self.verify(hash.clone(), password).await? {
                return Err(err(StatusCode::FORBIDDEN, "二级密码错误"));
            }
        }
        Ok(())
    }

    async fn remember_task_id(
        &self,
        account: &str,
        task_id: String,
        metadata: TaskMetadata,
    ) -> bool {
        let mut task_ids = self.task_ids.lock().await;
        if task_ids.len() >= 100 {
            task_ids.remove(0);
        }
        task_ids.push(TaskRef {
            account: account.into(),
            id: task_id,
            media_type_label: Some(metadata.media_type_label),
            keyword: metadata.keyword,
            resource_title: metadata.resource_title,
            destination: Some(metadata.destination),
            target_path: Some(metadata.target_path),
            submitted_at: Some(unix_timestamp()),
            verification: None,
        });
        self.persist_task_ids(&task_ids).await
    }

    async fn remember_task_verification(
        &self,
        account: &str,
        task_id: &str,
        verification: TaskVerification,
    ) -> bool {
        let mut task_ids = self.task_ids.lock().await;
        let Some(task) = task_ids
            .iter_mut()
            .find(|task| task.account == account && task.id == task_id)
        else {
            return false;
        };
        task.verification = Some(verification);
        self.persist_task_ids(&task_ids).await
    }

    async fn persist_task_ids(&self, task_ids: &[TaskRef]) -> bool {
        let Some(path) = &self.task_ids_file else {
            return true;
        };
        let mut contents = task_ids
            .iter()
            .filter_map(|task| serde_json::to_string(task).ok())
            .collect::<Vec<_>>()
            .join("\n");
        contents.push('\n');
        let temporary = path.with_extension("tmp");
        if tokio::fs::write(&temporary, contents).await.is_err() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if tokio::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600))
                .await
                .is_err()
            {
                let _ = tokio::fs::remove_file(&temporary).await;
                return false;
            }
        }
        tokio::fs::rename(&temporary, path).await.is_ok()
    }
}

#[derive(Deserialize)]
struct Credentials {
    username: String,
    password: String,
}

async fn login(
    State(state): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<Credentials>,
) -> Result<Response> {
    check_header(&headers)?;
    if state.trusted_proxy_identity(&headers, peer.ip()).is_some() {
        return Err(err(
            StatusCode::FORBIDDEN,
            "此入口使用 Pocket ID 登录，请使用右上角的身份退出入口。",
        ));
    }
    state.throttle(peer.ip()).await?;
    let correct = if let Some(password) = &state.config.password {
        use subtle::ConstantTimeEq;
        if input.password.len() > 1024 {
            return Err(bad("密码过长"));
        }
        bool::from(password.as_bytes().ct_eq(input.password.as_bytes()))
    } else {
        state
            .verify(state.config.password_hash.clone(), input.password)
            .await?
    };
    if !correct || input.username != state.config.username {
        return Err(err(StatusCode::UNAUTHORIZED, "用户名或密码错误"));
    }
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    let id: String = bytes.iter().map(|b| format!("{:02x}", b)).collect();
    let mut sessions = state.sessions.lock().await;
    sessions.retain(|_, s| s.expires > Instant::now());
    if let Some(old) = token(&headers) {
        sessions.remove(old);
    }
    if sessions.len() >= 256 {
        return Err(err(
            StatusCode::TOO_MANY_REQUESTS,
            "登录会话过多，请稍后重试",
        ));
    }
    sessions.insert(
        id.clone(),
        Session {
            expires: Instant::now() + SESSION_TTL,
        },
    );
    let mut response = Json(json!({"ok": true})).into_response();
    response.headers_mut().insert(
        "set-cookie",
        cookie(&state.config, &id, SESSION_TTL.as_secs()),
    );
    Ok(response)
}

async fn session(
    State(state): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Result<Json<Value>> {
    let proxy_user = state.authorize(&headers, peer.ip()).await?;
    let config = state.ctx.config.read().await;
    Ok(Json(
        json!({"username": proxy_user.as_deref().unwrap_or(&state.config.username), "auth_method": if proxy_user.is_some() { "pocket-id" } else { "password" }, "secondary_required": state.config.secondary_password_hash.is_some(), "download_path": config.openlist.download_path, "download_tool": config.openlist.download_tool, "media_types": config.openlist.media_types.iter().map(|m| json!({"id":m.id,"label":m.label})).collect::<Vec<_>>(), "allowed_sources": config.search.allowed_sources, "pansou_enabled": config.pansou.is_some(), "smartstrm": config.smartstrm}),
    ))
}

async fn logout(State(state): State<Arc<WebState>>, headers: HeaderMap) -> Result<Response> {
    check_header(&headers)?;
    if let Some(id) = token(&headers) {
        state.sessions.lock().await.remove(id);
    }
    let mut response = Json(json!({"ok": true})).into_response();
    response
        .headers_mut()
        .insert("set-cookie", cookie(&state.config, "", 0));
    Ok(response)
}

#[derive(Deserialize, Default)]
struct Action {
    action: String,
    #[serde(default)]
    task_id: String,
    #[serde(default)]
    task_account: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    destination: String,
    #[serde(default)]
    media_type_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    keyword: String,
    #[serde(default)]
    resource_title: String,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    allowed_sources: Vec<String>,
    secondary_password: Option<String>,
    #[serde(default)]
    smartstrm: Option<crate::config::SmartStrmConfig>,
}

fn valid_path(path: &str) -> Result<()> {
    if path.len() > 4096
        || !path.starts_with('/')
        || path.contains('\\')
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| p == "." || p == "..")
    {
        return Err(bad("请输入以 / 开头的绝对路径，不能包含 . 或 .. 路径段"));
    }
    Ok(())
}

fn valid_inbox_browse_path(path: &str, media_types: &[crate::config::MediaType]) -> Result<()> {
    valid_path(path)?;
    if media_types.iter().any(|media_type| {
        path == media_type.inbox_path
            || path.starts_with(&format!("{}/", media_type.inbox_path.trim_end_matches('/')))
    }) {
        Ok(())
    } else {
        Err(err(StatusCode::FORBIDDEN, "仅允许读取已配置的暂存目录。"))
    }
}
fn valid_name(name: &str) -> Result<()> {
    if name.len() > 255
        || !crate::utils::is_valid_path_component(name)
        || name.chars().any(char::is_control)
    {
        return Err(bad("文件名无效，不能包含路径分隔符"));
    }
    Ok(())
}
async fn action(
    State(state): State<Arc<WebState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(input): Json<Action>,
) -> Result<Json<Value>> {
    state.authorize(&headers, peer.ip()).await?;
    if !matches!(
        input.action.as_str(),
        "search" | "tools" | "download" | "tasks" | "verify_task"
    ) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "仅开放资源搜索、115 离线提交、任务状态查询及已提交任务的目标目录核对。",
        ));
    }
    let _permit = state
        .operations
        .try_acquire()
        .map_err(|_| err(StatusCode::TOO_MANY_REQUESTS, "操作过多，请稍后重试"))?;
    if matches!(
        input.action.as_str(),
        "remove" | "mkdir" | "download" | "refresh" | "settings"
    ) {
        state.secondary(peer.ip(), input.secondary_password).await?;
    }
    let client = &state.ctx.openlist;
    let result = match input.action.as_str() {
        "storages" => {
            json!({"kind": "storages", "items": client.storage_list().await.map_err(upstream)?})
        }
        "browse" => {
            let config = state.ctx.config.read().await;
            valid_inbox_browse_path(&input.path, &config.openlist.media_types)?;
            drop(config);
            json!({"kind": "files", "path": input.path, "items": client.fs_list(&input.path).await.map_err(upstream)?})
        }
        "file" => {
            valid_path(&input.path)?;
            let file = client.fs_get(&input.path).await.map_err(upstream)?;
            json!({"kind": "file", "name": file.name, "size": file.size, "url": file.raw_url})
        }
        "search" => {
            if input.keyword.trim().is_empty() || input.keyword.len() > 512 {
                return Err(bad("请输入 1–512 字节的搜索关键词"));
            }
            let allowed = state.ctx.config.read().await.search.allowed_sources.clone();
            let pansou_enabled = state.ctx.config.read().await.pansou.is_some();
            let sukebei_enabled = allowed.iter().any(|s| s == "sukebei");
            if !pansou_enabled && !sukebei_enabled {
                return Err(bad("请先配置 PanSou 或启用可用的搜索源"));
            }
            let (pansou, sukebei) = tokio::join!(
                async {
                    if pansou_enabled {
                        state.ctx.pansou.search(&input.keyword).await
                    } else {
                        Ok(vec![])
                    }
                },
                async {
                    if sukebei_enabled {
                        state.ctx.pansou.search_sukebei(&input.keyword).await
                    } else {
                        Ok(vec![])
                    }
                }
            );
            let mut warnings = Vec::new();
            if pansou.is_err() {
                warnings.push("PanSou 暂时不可用");
            }
            if sukebei.is_err() {
                warnings.push("Sukebei 暂时不可用");
            }
            if (!pansou_enabled || pansou.is_err()) && (!sukebei_enabled || sukebei.is_err()) {
                return Err(upstream("search unavailable"));
            }
            let mut items = pansou.unwrap_or_default();
            items.retain(|r| allowed.contains(&r.pan_type));
            items.extend(sukebei.unwrap_or_default());
            json!({"kind": "search", "items": items, "warnings": warnings})
        }
        "tasks" => {
            let task_ids = state.task_ids.lock().await.clone();
            let mut undone = Vec::new();
            let mut done = Vec::new();
            for task_ref in task_ids {
                let task_client = if task_ref.account == "videos" {
                    state
                        .ctx
                        .library_openlist
                        .as_ref()
                        .ok_or_else(|| bad("视频库账号未配置"))?
                } else {
                    client
                };
                let (task, result_state) = match task_client
                    .get_offline_download_task_info(&task_ref.id)
                    .await
                {
                    Ok(Some(task)) => {
                        let result_state = match task.state {
                            Some(0 | 1) => "running",
                            Some(2) if task.error.as_deref().unwrap_or("").is_empty() => {
                                "succeeded"
                            }
                            _ if !task.error.as_deref().unwrap_or("").is_empty() => "failed",
                            _ => "unknown",
                        };
                        (task, result_state)
                    }
                    Ok(None) => (
                        crate::api::openlist::TaskInfo {
                            id: task_ref.id.clone(),
                            name: task_ref
                                .resource_title
                                .clone()
                                .unwrap_or_else(|| "OpenList 任务记录已不存在".into()),
                            status: Some(
                                "OpenList 中已无此任务记录，实际下载/落盘状态未知。".into(),
                            ),
                            state: None,
                            start_time: None,
                            progress: 0.0,
                            total_bytes: 0,
                            error: None,
                        },
                        "unknown",
                    ),
                    Err(error) => {
                        tracing::error!("web own-task detail lookup failed: {error}");
                        return Err(upstream(error));
                    }
                };
                let mut task_value = serde_json::to_value(task)
                    .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "任务序列化失败"))?;
                if let Some(object) = task_value.as_object_mut() {
                    object.insert("result_state".into(), json!(result_state));
                    object.insert("media_type_label".into(), json!(task_ref.media_type_label));
                    object.insert("keyword".into(), json!(task_ref.keyword));
                    object.insert("resource_title".into(), json!(task_ref.resource_title));
                    object.insert("destination".into(), json!(task_ref.destination));
                    object.insert("target_path".into(), json!(task_ref.target_path));
                    object.insert("submitted_at".into(), json!(task_ref.submitted_at));
                    object.insert("task_account".into(), json!(task_ref.account));
                    object.insert("verification".into(), json!(task_ref.verification));
                }
                if result_state == "running" {
                    undone.push(task_value);
                } else {
                    done.push(task_value);
                }
            }
            json!({"kind": "tasks", "undone": undone, "done": done})
        }
        "verify_task" => {
            let task_ref = state
                .task_ids
                .lock()
                .await
                .iter()
                .find(|task| task.id == input.task_id && task.account == input.task_account)
                .cloned()
                .ok_or_else(|| bad("找不到本工作台记录的下载任务"))?;
            let destination = task_ref
                .destination
                .as_deref()
                .ok_or_else(|| bad("此旧任务没有保存目标目录，无法自动核对"))?;
            let target_path = task_ref
                .target_path
                .as_deref()
                .ok_or_else(|| bad("此旧任务没有保存目标目录，无法自动核对"))?;
            valid_path(target_path)?;
            let config = state.ctx.config.read().await;
            let mapped = config.openlist.media_types.iter().any(|media_type| {
                if destination == "inbox" && task_ref.account == "inbox" {
                    media_type.inbox_path == target_path
                } else if destination == "videos" && task_ref.account == "videos" {
                    media_type.videos_path == target_path
                } else {
                    false
                }
            });
            if !mapped {
                return Err(err(
                    StatusCode::CONFLICT,
                    "任务目标路径不再匹配当前配置，已停止目录核对。",
                ));
            }
            let target_client = if task_ref.account == "videos" {
                state
                    .ctx
                    .library_openlist
                    .as_ref()
                    .ok_or_else(|| bad("视频库账号未配置"))?
            } else {
                &state.ctx.openlist
            };
            drop(config);
            let verification = inspect_task_directory(target_client, target_path).await;
            let saved = state
                .remember_task_verification(&task_ref.account, &task_ref.id, verification.clone())
                .await;
            if !saved {
                tracing::error!("OpenList task directory verification could not be persisted");
            }
            json!({
                "kind": "verification",
                "task_id": task_ref.id,
                "verification": verification,
                "saved": saved,
            })
        }
        "tools" => {
            // 115 Open is registered by the target storage driver and is not
            // returned by OpenList's generic HTTP/aria2 offline-tool list.
            json!({"kind": "tools", "items": ["115 Open"]})
        }
        "download" => {
            let config = state.ctx.config.read().await;
            let media_type = config
                .openlist
                .media_types
                .iter()
                .find(|m| m.id == input.media_type_id)
                .ok_or_else(|| bad("请选择有效的媒体类型"))?;
            let (target_client, target_path, account) = match input.destination.as_str() {
                "inbox" => (&state.ctx.openlist, &media_type.inbox_path, "inbox"),
                "videos" => (
                    state
                        .ctx
                        .library_openlist
                        .as_ref()
                        .ok_or_else(|| bad("视频库账号未配置"))?,
                    &media_type.videos_path,
                    "videos",
                ),
                _ => return Err(bad("请选择暂存或直接入库")),
            };
            if !valid_path(target_path).is_ok() {
                return Err(bad("媒体类型映射路径无效"));
            }
            let target_path = target_path.clone();
            let media_type_label = media_type.label.clone();
            drop(config);
            if input.keyword.len() > 512
                || input.resource_title.len() > 512
                || input
                    .keyword
                    .chars()
                    .chain(input.resource_title.chars())
                    .any(char::is_control)
            {
                return Err(bad("检索关键词或资源标题无效"));
            }
            if input.urls.len() != 1 || input.tool != "115 Open" {
                return Err(bad("每次只允许选择一个链接，并使用 115 Open"));
            }
            for link in &input.urls {
                let url = url::Url::parse(link).map_err(|_| bad("下载链接格式无效"))?;
                if url.scheme() != "magnet" {
                    return Err(bad("只提交磁力链接；115 分享请使用 115 官方转存。"));
                }
            }
            let task_id = target_client
                .add_offline_download(input.urls, &input.tool, &target_path)
                .await
                .map_err(upstream)?;
            if let Some(task_id) = task_id {
                if state
                    .remember_task_id(
                        account,
                        task_id,
                        TaskMetadata {
                            media_type_label,
                            keyword: (!input.keyword.trim().is_empty())
                                .then(|| input.keyword.trim().to_owned()),
                            resource_title: (!input.resource_title.trim().is_empty())
                                .then(|| input.resource_title.trim().to_owned()),
                            destination: input.destination.clone(),
                            target_path,
                        },
                    )
                    .await
                {
                    json!({"kind": "message", "state": "submitted", "text": "OpenList 已接收提交请求。该状态不代表文件已落盘；任务异常时可在任务卡刷新目标目录查看文件证据，不要仅凭目录中有文件就认定下载完整。"})
                } else {
                    tracing::error!(
                        "OpenList task history could not be persisted after submission"
                    );
                    json!({"kind": "message", "state": "submitted_untracked", "text": "OpenList 已接收提交，但本机任务记录保存失败。不要重复提交；请直接核对暂存目录。"})
                }
            } else {
                json!({"kind": "message", "state": "unknown", "text": "OpenList 返回重复或不明确结果。不要再次提交；先在目标暂存目录核对文件。"})
            }
        }
        "refresh" => {
            valid_path(&input.path)?;
            client
                .fs_list_refresh(&input.path)
                .await
                .map_err(upstream)?;
            json!({"kind": "message", "text": format!("缓存已刷新：{}", input.path)})
        }
        "mkdir" => {
            valid_path(&input.path)?;
            valid_name(&input.name)?;
            client
                .fs_mkdir(&format!(
                    "{}/{}",
                    input.path.trim_end_matches('/'),
                    input.name
                ))
                .await
                .map_err(upstream)?;
            json!({"kind": "message", "text": "文件夹已创建。"})
        }
        "remove" => {
            valid_path(&input.path)?;
            valid_name(&input.name)?;
            client
                .fs_remove(&input.path, vec![input.name])
                .await
                .map_err(upstream)?;
            json!({"kind": "message", "text": "删除操作已完成。"})
        }
        "settings" => {
            valid_path(&input.path)?;
            if let Some(webhook) = &input.smartstrm {
                webhook.validate().map_err(bad)?;
            }
            if input.tool.trim().is_empty()
                || input.tool.len() > 128
                || input.allowed_sources.len() > 50
                || input.allowed_sources.iter().any(|s| s.len() > 64)
            {
                return Err(bad("下载工具或搜索源配置无效"));
            }
            state
                .ctx
                .config
                .write()
                .await
                .update_and_save(|cfg| {
                    cfg.openlist.download_path = input.path;
                    cfg.openlist.download_tool = input.tool;
                    cfg.search.allowed_sources = input.allowed_sources;
                    if let Some(webhook) = input.smartstrm {
                        cfg.smartstrm = webhook;
                    }
                })
                .map_err(|_| {
                    err(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "配置保存失败，请检查 config.yaml 的写入权限",
                    )
                })?;
            json!({"kind": "message", "text": "设置已保存。"})
        }
        _ => return Err(bad("不支持的操作")),
    };
    Ok(Json(result))
}
