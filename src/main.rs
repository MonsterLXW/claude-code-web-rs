mod pty;
mod session;
mod store;
mod ws;

use axum::extract::State;
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;
use tower_http::services::{ServeDir, ServeFile};

use session::AppState;
use store::UserRec;

type BoxState = Arc<AppState>;

fn cookie_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let mut kv = part.splitn(2, '=');
        match (kv.next(), kv.next()) {
            (Some(k), Some(v)) if k.trim() == "cc_web_session" => Some(v.trim().to_string()),
            _ => None,
        }
    })
}

fn auth_user(state: &AppState, headers: &HeaderMap) -> Option<UserRec> {
    let token = cookie_token(headers)?;
    state.store.lock().unwrap().user_by_token(&token)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": "Unauthorized", "authRequired": true })),
    )
        .into_response()
}

const PUBLIC_PATHS: [&str; 6] = [
    "/auth-status",
    "/auth-verify",
    "/api/signup",
    "/api/login",
    "/",
    "/manifest.json",
];

#[tokio::main]
async fn main() {
    let base_folder = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
    let state = Arc::new(AppState::new(base_folder));
    state.load_sessions();

    let public_dir = std::path::Path::new("public");

    let app = Router::new()
        .route("/", get(root))
        .route("/auth-status", get(auth_status))
        .route("/auth-verify", post(auth_verify))
        .route("/api/signup", post(signup))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/me", get(me))
        .route("/api/config", get(config))
        .route("/api/sessions/list", get(list_sessions))
        .route("/api/sessions/create", post(create_session))
        .route("/api/sessions/{id}", get(get_session).delete(delete_session))
        .route("/api/folders", get(folders))
        .route("/api/folders/select", post(select_folder))
        .route("/api/create-folder", post(create_folder))
        .route("/api/set-working-dir", post(set_working_dir))
        .route("/api/close-session", post(close_session))
        .route("/icon-16.png", get(icon))
        .route("/icon-32.png", get(icon))
        .route("/icon-144.png", get(icon))
        .route("/icon-180.png", get(icon))
        .fallback_service(
            ServeDir::new(public_dir).fallback(ServeFile::new(public_dir.join("index.html"))),
        )
        .layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_gate,
        ))
        .with_state(state);

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(8199);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", port)).await.unwrap();
    println!("[ccweb-rs] listening on http://0.0.0.0:{}", port);
    axum::serve(listener, app).await.unwrap();
}

async fn auth_gate(
    State(state): State<BoxState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    // Gate only the API surface; the root page and static assets are public
    // (the login screen is client-side), and the WS upgrade authenticates
    // inside ws_upgrade itself.
    let path = req.uri().path().to_string();
    let gated = path.starts_with("/api/") && !PUBLIC_PATHS.contains(&path.as_str());
    if gated && auth_user(&state, req.headers()).is_none() {
        return unauthorized();
    }
    next.run(req).await
}

/// Root route: WebSocket upgrade when the client asks for one, otherwise the
/// SPA shell.
async fn root(State(state): State<BoxState>, req: axum::extract::Request) -> Response {
    let is_ws = req
        .headers()
        .get("upgrade")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false);
    if is_ws {
        return ws::ws_upgrade(State(state), req).await;
    }
    static INDEX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let html = INDEX.get_or_init(|| {
        std::fs::read_to_string(std::path::Path::new("public/index.html")).unwrap_or_default()
    });
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8".to_string())],
        html.clone(),
    )
        .into_response()
}

async fn auth_status(
    State(state): State<BoxState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let user = auth_user(&state, &headers);
    Json(json!({
        "authRequired": true,
        "authenticated": user.is_some(),
        "mode": "accounts",
        "user": user.as_ref().map(|u| json!({
            "email": u.email, "role": u.role, "workspace": u.workspace
        })),
    }))
}

async fn auth_verify(
    State(state): State<BoxState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    Json(json!({ "valid": auth_user(&state, &headers).is_some() }))
}

fn rate_limited(state: &AppState, key: &str) -> bool {
    let mut attempts = state.login_attempts.lock().unwrap();
    let now = std::time::Instant::now();
    let entry = attempts.entry(key.to_string()).or_insert((0, now));
    if entry.1.elapsed() > std::time::Duration::from_secs(600) {
        *entry = (0, now);
    }
    entry.0 += 1;
    entry.0 > 10
}

async fn signup(
    State(state): State<BoxState>,
    Json(body): Json<Value>,
) -> Response {
    let email = body.get("email").and_then(|v| v.as_str()).unwrap_or("");
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if rate_limited(&state, &email.trim().to_lowercase()) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Too many attempts, please slow down" })),
        )
            .into_response();
    }
    match state.store.lock().unwrap().signup(email, password) {
        Ok(u) => Json(json!({
            "success": true,
            "user": { "email": u.email, "role": u.role, "workspace": u.workspace },
        }))
        .into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))).into_response(),
    }
}

async fn login(
    State(state): State<BoxState>,
    _headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let email = body.get("email").and_then(|v| v.as_str()).unwrap_or("");
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if rate_limited(&state, &email.trim().to_lowercase()) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Too many attempts, please slow down" })),
        )
            .into_response();
    }
    match state.store.lock().unwrap().login(email, password) {
        Ok((token, u)) => {
            state.login_attempts.lock().unwrap().remove(&email.trim().to_lowercase());
            (
            StatusCode::OK,
            [(
                SET_COOKIE,
                format!(
                    "cc_web_session={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
                    token,
                    7 * 24 * 3600
                ),
            )],
            Json(json!({
                "success": true,
                "user": { "email": u.email, "role": u.role, "workspace": u.workspace },
            })),
            )
                .into_response()
        }
        Err(e) => (StatusCode::UNAUTHORIZED, Json(json!({ "error": e }))).into_response(),
    }
}

async fn logout(State(state): State<BoxState>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(token) = cookie_token(&headers) {
        state.store.lock().unwrap().logout(&token);
    }
    (
        [(SET_COOKIE, "cc_web_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0".to_string())],
        Json(json!({ "success": true })),
    )
}

async fn me(State(state): State<BoxState>, headers: HeaderMap) -> Response {
    match auth_user(&state, &headers) {
        Some(u) => Json(json!({
            "user": { "email": u.email, "role": u.role, "workspace": u.workspace },
        }))
        .into_response(),
        None => unauthorized(),
    }
}

async fn config(State(state): State<BoxState>, headers: HeaderMap) -> impl IntoResponse {
    let email = auth_user(&state, &headers).map(|u| u.email).unwrap_or_default();
    Json(json!({
        "folderMode": true,
        "selectedWorkingDir": state.selected_working_dir.lock().unwrap().get(&email).cloned().flatten(),
        "baseFolder": state.base_folder.display().to_string(),
        "aliases": { "claude": "Claude", "codex": "Codex", "agent": "Cursor" },
    }))
}

fn session_json(s: &session::Session) -> Value {
    json!({
        "id": s.id,
        "name": s.name.lock().unwrap().clone(),
        "created": s.created,
        "active": s.active.load(std::sync::atomic::Ordering::SeqCst),
        "workingDir": s.working_dir,
        "connectedClients": 0,
        "lastActivity": s.last_activity,
    })
}

fn can_access(user: Option<&UserRec>, s: &session::Session) -> bool {
    match (&s.owner, user) {
        // owned session: visible to its owner, or to the owner role (admin)
        (Some(o), Some(u)) if u.role != "owner" => o == &u.email,
        // unowned/anonymous sessions: owner role only, so regular users
        // never stumble into someone else's (or anonymous) session
        (None, Some(u)) => u.role == "owner",
        _ => true,
    }
}

async fn list_sessions(State(state): State<BoxState>, headers: HeaderMap) -> impl IntoResponse {
    let user = auth_user(&state, &headers);
    let sessions = state.sessions.lock().unwrap();
    let list: Vec<Value> = sessions
        .values()
        .filter(|s| can_access(user.as_ref(), s))
        .map(|s| session_json(s))
        .collect();
    Json(json!({ "sessions": list }))
}

async fn create_session(
    State(state): State<BoxState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let user = match auth_user(&state, &headers) {
        Some(u) => u,
        None => return unauthorized(),
    };
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let working_dir = body.get("workingDir").and_then(|v| v.as_str()).map(|s| s.to_string());
    let root = state.sandbox_root_for(Some(&user.email));
    let name = if name.is_empty() {
        format!("Session {}", chrono::Local::now().format("%m/%d/%Y, %I:%M:%S %p"))
    } else {
        name
    };
    let dir = working_dir
        .map(|w| {
            let p = std::path::Path::new(&w);
            if p.is_absolute() {
                w
            } else {
                root.join(p).display().to_string()
            }
        })
        .unwrap_or_else(|| state.ensure_project_dir(&root, &name).display().to_string());
    let s = session::Session::new(uuid::Uuid::new_v4().to_string(), name.clone(), Some(user.email), dir.clone());
    let sid = s.id.clone();
    state.sessions.lock().unwrap().insert(sid.clone(), s);
    state.save_sessions();
    Json(json!({
        "success": true,
        "sessionId": sid,
        "session": { "id": sid, "name": name, "workingDir": dir },
    }))
    .into_response()
}

async fn get_session(
    State(state): State<BoxState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let user = match auth_user(&state, &headers) {
        Some(u) => u,
        None => return unauthorized(),
    };
    let sessions = state.sessions.lock().unwrap();
    match sessions.get(&id) {
        Some(s) if can_access(Some(&user), s) => Json(session_json(s)).into_response(),
        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": "Session not found" }))).into_response(),
    }
}

async fn delete_session(
    State(state): State<BoxState>,
    headers: HeaderMap,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> Response {
    let user = match auth_user(&state, &headers) {
        Some(u) => u,
        None => return unauthorized(),
    };
    let mut sessions = state.sessions.lock().unwrap();
    match sessions.get(&id) {
        Some(s) if can_access(Some(&user), s) => {
            if let Some(c) = s.ctl.lock().unwrap().child.as_mut() {
                let _ = c.kill();
            }
            sessions.remove(&id);
            drop(sessions);
            state.save_sessions();
            Json(json!({ "success": true, "message": "Session deleted" })).into_response()
        }
        _ => (StatusCode::NOT_FOUND, Json(json!({ "error": "Session not found" }))).into_response(),
    }
}

async fn folders(
    State(state): State<BoxState>,
    headers: HeaderMap,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
) -> Response {
    let user = match auth_user(&state, &headers) {
        Some(u) => u,
        None => return unauthorized(),
    };
    let root = state.sandbox_root_for(Some(&user.email));
    let is_owner = user.role == "owner";
    let requested = query
        .as_deref()
        .and_then(|q| {
            q.split('&').find_map(|pair| {
                let mut kv = pair.splitn(2, '=');
                match (kv.next(), kv.next()) {
                    (Some("path"), Some(v)) => Some(urldecode(v)),
                    _ => None,
                }
            })
        })
        .unwrap_or_else(|| root.display().to_string());
    let current = std::path::Path::new(&requested);
    if !is_owner && !current.starts_with(&root) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "Access denied: Path is outside the allowed directory",
                "message": "Access to this directory is not allowed",
            })),
        )
            .into_response();
    }
    let mut folders: Vec<Value> = std::fs::read_dir(current)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .filter(|e| {
                    e.file_name().to_string_lossy().starts_with('.') == false
                })
                .map(|e| {
                    json!({
                        "name": e.file_name().to_string_lossy(),
                        "path": e.path().display().to_string(),
                        "isDirectory": true,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    folders.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    let parent = current.parent();
    let can_go_up = if is_owner {
        parent.is_some() && parent != Some(current)
    } else {
        parent.map(|p| p.starts_with(&root)).unwrap_or(false) && parent != Some(current)
    };
    Json(json!({
        "currentPath": current.display().to_string(),
        "parentPath": if can_go_up { parent.map(|p| p.display().to_string()) } else { None },
        "folders": folders,
        "home": state.sandbox_root_for(Some(&user.email)).display().to_string(),
        "baseFolder": state.base_folder.display().to_string(),
    }))
    .into_response()
}

fn urldecode(s: &str) -> String {
    let mut out = String::new();
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'%' => {
                let h1 = bytes.next().unwrap_or(b'0');
                let h2 = bytes.next().unwrap_or(b'0');
                let hex = format!("{}{}", h1 as char, h2 as char);
                if let Ok(v) = u8::from_str_radix(&hex, 16) {
                    out.push(v as char);
                }
            }
            b'+' => out.push(' '),
            _ => out.push(b as char),
        }
    }
    out
}

async fn select_folder(
    State(state): State<BoxState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let user = match auth_user(&state, &headers) {
        Some(u) => u,
        None => return unauthorized(),
    };
    let selected = body
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let root = state.sandbox_root_for(Some(&user.email));
    let p = std::path::Path::new(&selected);
    let resolved = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
    if !resolved.starts_with(&root) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "Access denied: Path is outside the allowed directory",
                "message": "Cannot select directory outside your workspace",
            })),
        )
            .into_response();
    }
    if !resolved.is_dir() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid directory path" })),
        )
            .into_response();
    }
    state
        .selected_working_dir
        .lock()
        .unwrap()
        .insert(user.email.clone(), Some(resolved.display().to_string()));
    Json(json!({
        "success": true,
        "workingDir": resolved.display().to_string(),
    }))
    .into_response()
}

async fn create_folder(
    State(state): State<BoxState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let user = match auth_user(&state, &headers) {
        Some(u) => u,
        None => return unauthorized(),
    };
    let folder_name = body
        .get("folderName")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if folder_name.is_empty() || folder_name.contains('/') || folder_name.contains('\\') {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "Invalid folder name" })),
        )
            .into_response();
    }
    let root = state.sandbox_root_for(Some(&user.email));
    let parent = body
        .get("parentPath")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| root.display().to_string());
    let full = std::path::Path::new(&parent).join(&folder_name);
    if !full.starts_with(&root) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "message": "Cannot create folder outside the allowed area" })),
        )
            .into_response();
    }
    if full.exists() {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "message": "Folder already exists" })),
        )
            .into_response();
    }
    match std::fs::create_dir_all(&full) {
        Ok(_) => Json(json!({
            "success": true,
            "path": full.display().to_string(),
            "message": format!("Folder \"{}\" created successfully", folder_name),
        }))
        .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": format!("Failed to create folder: {}", e) })),
        )
            .into_response(),
    }
}

async fn set_working_dir(
    State(state): State<BoxState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let user = match auth_user(&state, &headers) {
        Some(u) => u,
        None => return unauthorized(),
    };
    let selected = body
        .get("path")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let root = state.sandbox_root_for(Some(&user.email));
    let p = std::path::Path::new(&selected);
    let resolved = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
    if !resolved.starts_with(&root) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "Access denied: Path is outside the allowed directory",
                "message": "Cannot set working directory outside your workspace",
            })),
        )
            .into_response();
    }
    if !resolved.is_dir() {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Directory does not exist" })),
        )
            .into_response();
    }
    state
        .selected_working_dir
        .lock()
        .unwrap()
        .insert(user.email.clone(), Some(resolved.display().to_string()));
    Json(json!({
        "success": true,
        "workingDir": resolved.display().to_string(),
    }))
    .into_response()
}

async fn close_session(State(state): State<BoxState>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(u) = auth_user(&state, &headers) {
        state
            .selected_working_dir
            .lock()
            .unwrap()
            .insert(u.email, None);
    }
    Json(json!({ "success": true, "message": "Working directory cleared" }))
}

async fn icon(uri: axum::http::Uri) -> Response {
    let size: String = uri
        .path()
        .trim_start_matches("/icon-")
        .trim_end_matches(".png")
        .to_string();
    let svg = format!(
        "<svg width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\" xmlns=\"http://www.w3.org/2000/svg\">\
         <rect width=\"{}\" height=\"{}\" fill=\"#0B0D10\" rx=\"{}\"/>\
         <text x=\"50%\" y=\"50%\" dominant-baseline=\"middle\" text-anchor=\"middle\" \
         font-family=\"monospace\" font-size=\"{}px\" font-weight=\"bold\" fill=\"#568BFF\">CC</text></svg>",
        size, size, size, size, size, size,
        (size.parse::<f64>().unwrap_or(64.0) * 0.18),
        size.parse::<f64>().unwrap_or(64.0) * 0.4
    );
    (
        [(axum::http::header::CONTENT_TYPE, "image/svg+xml".to_string())],
        svg,
    )
        .into_response()
}