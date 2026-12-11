use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::sync::broadcast;

use crate::session::{AppState, Session};

fn txt(v: serde_json::Value) -> Message {
    Message::Text(v.to_string().into())
}

fn cookie_email(headers: &axum::http::HeaderMap) -> Option<String> {
    let raw = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    raw.split(';').find_map(|part| {
        let mut kv = part.splitn(2, '=');
        match (kv.next(), kv.next()) {
            (Some(k), Some(v)) if k.trim() == "cc_web_session" => Some(v.trim().to_string()),
            _ => None,
        }
    })
}

pub async fn ws_upgrade(
    State(state): State<Arc<AppState>>,
    req: Request,
) -> Response {
    let email = cookie_email(req.headers())
        .and_then(|token| state.store.lock().unwrap().user_by_token(&token))
        .map(|u| u.email);

    match email {
        Some(email) => {
            let (mut parts, _body) = req.into_parts();
            let upgrade = WebSocketUpgrade::from_request_parts(&mut parts, &state).await;
            match upgrade {
                Ok(u) => u
                    .on_upgrade(move |ws| {
                        let state = state.clone();
                        let email = email.clone();
                        async move { handle_socket(ws, state, email).await }
                    })
                    .into_response(),
                Err(_) => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    axum::Json(serde_json::json!({ "error": "WebSocket upgrade failed" })),
                )
                    .into_response(),
            }
        }
        None => (
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({ "error": "Unauthorized", "authRequired": true })),
        )
            .into_response(),
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                match chars.peek() {
                    Some('[') => {
                        chars.next();
                        for c2 in chars.by_ref() {
                            if c2.is_ascii_alphabetic() {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        for c2 in chars.by_ref() {
                            if c2 == '\u{7}' {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

fn llm_config() -> (String, String, String) {
    // Default endpoint; overridable via CCWEB_LLM_BASE_URL and via the env
    // block in ~/.claude/settings.json (applied below)
    let mut base = std::env::var("CCWEB_LLM_BASE_URL")
        .unwrap_or_else(|_| "http://localhost:8890".to_string());
    let mut model = "Qwen4-35B-A3B-Abliterated".to_string();
    let mut token = "local".to_string();
    if let Ok(s) = std::fs::read_to_string(
        crate::session::home_dir().join(".claude").join("settings.json"),
    ) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
            if let Some(e) = v.get("env").and_then(|v| v.as_object()) {
                if let Some(b) = e.get("ANTHROPIC_BASE_URL").and_then(|v| v.as_str()) {
                    base = b.to_string();
                }
                if let Some(m) = e.get("ANTHROPIC_MODEL").and_then(|v| v.as_str()) {
                    model = m.to_string();
                }
                if let Some(t) = e.get("ANTHROPIC_AUTH_TOKEN").and_then(|v| v.as_str()) {
                    token = t.to_string();
                }
            }
        }
    }
    (base, model, token)
}

/// Ask the configured LLM for a short session title and broadcast the rename.
fn auto_name(state: Arc<AppState>, session: Arc<crate::session::Session>) {
    tokio::spawn(async move {
        let conv: String = {
            let c = session.conversation.lock().unwrap();
            c.iter().cloned().collect::<Vec<_>>().join("\n")
        };
        if conv.trim().is_empty() {
            return;
        }
        let snippet: String = conv
            .chars()
            .rev()
            .take(1500)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let (base, model, token) = llm_config();
        let url = format!("{}/v1/chat/completions", base.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": model,
            "max_tokens": 600,
            "messages": [
                {"role": "system", "content": "You name coding sessions for a tab bar. Reply with ONLY a 2-5 word title. No quotes, no trailing punctuation."},
                {"role": "user", "content": format!("Name this coding session from its conversation:\n\n{}", snippet)}
            ]
        });
        let title = tokio::task::spawn_blocking(move || -> Option<String> {
            let agent = ureq::Agent::new();
            let resp = agent
                .post(&url)
                .set("Authorization", &format!("Bearer {}", token))
                .set("Content-Type", "application/json")
                .send_string(&body.to_string());
            match resp {
                Ok(r) => {
                    let v: serde_json::Value = serde_json::from_str(&r.into_string().ok()?).ok()?;
                    let msg = &v["choices"][0]["message"];
                    // reasoning models may put the answer in reasoning_content
                    let content = msg["content"].as_str().unwrap_or("").trim();
                    if !content.is_empty() {
                        return Some(content.to_string());
                    }
                    let reasoning = msg["reasoning_content"].as_str().unwrap_or("");
                    let last = reasoning
                        .lines()
                        .rev()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if last.is_empty() {
                        None
                    } else {
                        Some(
                            last.trim_start_matches(|c: char| c.is_whitespace())
                                .trim_start_matches("Title:")
                                .trim_start_matches("title:")
                                .trim_matches('"')
                                .trim()
                                .chars()
                                .take(40)
                                .collect(),
                        )
                    }
                }
                Err(e) => {
                    eprintln!("[auto_name] request failed: {:?}", e);
                    None
                }
            }
        })
        .await
        .ok()
        .flatten();
        eprintln!("[auto_name] title result: {:?}", title);
        if let Some(mut t) = title {
            t = t.trim().trim_matches('"').trim().to_string();
            if !t.is_empty() && t.chars().count() <= 40 {
                *session.name.lock().unwrap() = t.clone();
                let rename_msg = serde_json::json!({
                    "type": "session_renamed",
                    "sessionId": session.id,
                    "name": t,
                }).to_string();
                session.pending_ctrl.lock().unwrap().push(rename_msg.clone());
                let _ = session.tx.send(rename_msg);
                state.save_sessions();
            }
        }
    });
}

/// Resolve the session a message belongs to: the joined one, else the user's
/// most recent, else create one — notifying the client of create/join.
async fn ensure_joined(
    state: &Arc<AppState>,
    email: &str,
    joined: &mut Option<Arc<crate::session::Session>>,
    rx: &mut Option<broadcast::Receiver<String>>,
    sender: &mut futures_util::stream::SplitSink<WebSocket, Message>,
) -> Arc<crate::session::Session> {
    if let Some(s) = joined.clone() {
        return s;
    }
    let existing = {
        let sessions = state.sessions.lock().unwrap();
        sessions
            .values()
            .filter(|x| x.owner.as_deref() == Some(email))
            .max_by(|a, b| a.created.cmp(&b.created))
            .cloned()
    };
    let s = existing.unwrap_or_else(|| {
        let root = state.sandbox_root_for(Some(&email));
        let name = format!("Session {}", chrono::Local::now().format("%m/%d/%Y, %I:%M:%S %p"));
        let dir = state.ensure_project_dir(&root, &name).display().to_string();
        let s = crate::session::Session::new(
            uuid::Uuid::new_v4().to_string(),
            name,
            Some(email.to_string()),
            dir,
        );
        let sid = s.id.clone();
        state.sessions.lock().unwrap().insert(sid, s.clone());
        s
    });
    let _ = sender
        .send(txt(serde_json::json!({
            "type": "session_created",
            "sessionId": s.id,
            "sessionName": s.name.lock().unwrap().clone(),
            "workingDir": s.working_dir,
        })))
        .await;
    let buf: Vec<String> = s.buffer.lock().unwrap().iter().cloned().collect();
    let _ = sender
        .send(txt(serde_json::json!({
            "type": "session_joined",
            "sessionId": s.id,
            "sessionName": s.name.lock().unwrap().clone(),
            "workingDir": s.working_dir,
            "active": s.active.load(std::sync::atomic::Ordering::SeqCst),
            "outputBuffer": buf,
        })))
        .await;
    *joined = Some(s.clone());
    *rx = Some(s.tx.subscribe());
    s
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>, email: String) {
    let (mut sender, mut receiver) = socket.split();
    let conn_id = uuid::Uuid::new_v4().to_string();
    let mut joined: Option<Arc<Session>> = None;
    let mut rx: Option<broadcast::Receiver<String>> = None;

    let _ = sender
        .send(txt(serde_json::json!({
            "type": "connected",
            "connectionId": conn_id
        })))
        .await;

    loop {
        // drain any queued control messages (e.g. session_renamed)
        let ctrl: Vec<String> = match joined.clone() {
            Some(s) => {
                let mut v = s.pending_ctrl.lock().unwrap();
                std::mem::take(&mut *v)
            }
            None => Vec::new(),
        };
        for c in ctrl {
            let _ = sender
                .send(txt(serde_json::from_str::<serde_json::Value>(&c).unwrap_or_else(|_| {
                    serde_json::json!({ "type": "output", "data": c })
                })))
                .await;
        }
        tokio::select! {
            msg = receiver.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        if text.len() > 65_536 {
                            let _ = sender.send(txt(serde_json::json!({
                                "type": "error",
                                "message": "Message too large (64 KB limit)"
                            }))).await;
                            continue;
                        }
                        let v: serde_json::Value = match serde_json::from_str(&text) {
                            Ok(v) => v,
                            Err(_) => {
                                let _ = sender.send(txt(serde_json::json!({
                                    "type": "error",
                                    "message": "Invalid JSON"
                                }))).await;
                                continue;
                            }
                        };
                        let t = v.get("type").and_then(|t| t.as_str()).unwrap_or("").to_string();
                        match t.as_str() {
                            "create_session" => {
                                let over = {
                                    let sessions = state.sessions.lock().unwrap();
                                    sessions
                                        .values()
                                        .filter(|x| x.owner.as_deref() == Some(email.as_str()))
                                        .count()
                                        >= 25
                                };
                                if over {
                                    let _ = sender.send(txt(serde_json::json!({
                                        "type": "error",
                                        "message": "Session limit reached (25 per user). Delete unused sessions first."
                                    }))).await;
                                    continue;
                                }
                                let name = v.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string();
                                let working_dir = v.get("workingDir").and_then(|n| n.as_str()).map(|s| s.to_string());
                                let (sid, dir, sname) = {
                                    let mut sessions = state.sessions.lock().unwrap();
                                    let root = state.sandbox_root_for(Some(&email));
                                    let is_owner = state
                                        .store
                                        .lock()
                                        .unwrap()
                                        .users
                                        .get(&email)
                                        .map(|u| u.role == "owner")
                                        .unwrap_or(false);
                                    let name = if name.is_empty() {
                                        format!("Session {}", chrono::Local::now().format("%m/%d/%Y, %I:%M:%S %p"))
                                    } else { name };
                                    let dir = if is_owner {
                                        // Owner: any path; default to home so the
                                        // agent can roam the whole filesystem
                                        working_dir
                                            .map(|w| {
                                                let p = std::path::Path::new(&w);
                                                if p.is_absolute() { w } else {
                                                    root.join(p).display().to_string()
                                                }
                                            })
                                            .unwrap_or_else(|| root.display().to_string())
                                    } else {
                                        working_dir
                                            .map(|w| {
                                                let p = std::path::Path::new(&w);
                                                if p.is_absolute() { w } else {
                                                root.join(p).display().to_string()
                                            }
                                            })
                                            .unwrap_or_else(|| state.ensure_project_dir(&root, &name).display().to_string())
                                    };
                                    let s = Session::new(
                                        uuid::Uuid::new_v4().to_string(),
                                        name.clone(),
                                        Some(email.clone()),
                                        dir.clone(),
                                    );
                                    let sid = s.id.clone();
                                    sessions.insert(sid.clone(), s);
                                    (sid, dir, name)
                                };
                                state.save_sessions();
                                let _ = sender.send(txt(serde_json::json!({
                                    "type": "session_created",
                                    "sessionId": sid,
                                    "sessionName": sname,
                                    "workingDir": dir,
                                }))).await;
                            }
                            "join_session" => {
                                let sid = v.get("sessionId").and_then(|s| s.as_str()).unwrap_or("").to_string();
                                let s = state.sessions.lock().unwrap().get(&sid).cloned();
                                match s {
                                    Some(s) => {
                                        let role = state
                                            .store
                                            .lock()
                                            .unwrap()
                                            .users
                                            .get(&email)
                                            .map(|u| u.role.clone())
                                            .unwrap_or_default();
                                        let ok = role == "owner"
                                            || s.owner
                                                .as_deref()
                                                .map(|o| o == email.as_str())
                                                .unwrap_or(true);
                                        if !ok {
                                            let _ = sender.send(txt(serde_json::json!({
                                                "type": "error",
                                                "message": "This session belongs to another user"
                                            }))).await;
                                            continue;
                                        }
                                        joined = Some(s.clone());
                                        rx = Some(s.tx.subscribe());
                                        let buf: Vec<String> = s.buffer.lock().unwrap().iter().cloned().collect();
                                        let _ = sender.send(txt(serde_json::json!({
                                            "type": "session_joined",
                                            "sessionId": s.id,
                                            "sessionName": s.name.lock().unwrap().clone(),
                                            "workingDir": s.working_dir,
                                            "assistant": s.agent.lock().unwrap().clone()
                                                .unwrap_or_else(|| "claude".to_string()),
                                            "active": s.active.load(std::sync::atomic::Ordering::SeqCst),
                                            "outputBuffer": buf,
                                        }))).await;
                                    }
                                    None => {
                                        let _ = sender.send(txt(serde_json::json!({
                                            "type": "error",
                                            "message": "Session not found"
                                        }))).await;
                                    }
                                }
                            }
                            "leave_session" => {
                                joined = None;
                                rx = None;
                                let _ = sender.send(txt(serde_json::json!({ "type": "session_left" }))).await;
                            }
                            "start_claude" | "start_codex" | "start_agent" => {
                                let assistant = match t.as_str() {
                                    "start_claude" => "claude",
                                    "start_codex" => "codex",
                                    _ => "agent",
                                };
                                // Resolve the session to start in: the joined one,
                                // else the user's most recent, else create one
                                let s = ensure_joined(&state, &email, &mut joined, &mut rx, &mut sender).await;
                                let cols = v.get("options").and_then(|o| o.get("cols")).and_then(|c| c.as_u64()).unwrap_or(120) as u16;
                                let rows = v.get("options").and_then(|o| o.get("rows")).and_then(|c| c.as_u64()).unwrap_or(30) as u16;
                                let skip = v.get("options").and_then(|o| o.get("dangerouslySkipPermissions")).and_then(|c| c.as_bool()).unwrap_or(false);
                                let owner = state
                                    .store
                                    .lock()
                                    .unwrap()
                                    .users
                                    .get(&email)
                                    .map(|u| u.role == "owner")
                                    .unwrap_or(false);
                                if s.active.load(std::sync::atomic::Ordering::SeqCst) {
                                    // already running: just confirm, don't respawn
                                    let _ = sender.send(txt(serde_json::json!({
                                        "type": format!("{}_started", assistant),
                                        "sessionId": s.id
                                    }))).await;
                                } else {
                                match crate::pty::spawn_agent(assistant, &s.working_dir, &email, owner, cols, rows, skip, s.tx.clone()) {
                                    Ok(spawned) => {
                                        {
                                            let mut ctl = s.ctl.lock().unwrap();
                                            ctl.writer = spawned.ctl.writer;
                                            ctl.master = spawned.ctl.master;
                                            ctl.child = spawned.ctl.child;
                                            ctl.cols = cols;
                                            ctl.rows = rows;
                                        }
                                        s.active.store(true, std::sync::atomic::Ordering::SeqCst);
                                        *s.agent.lock().unwrap() = Some(assistant.to_string());
                                        *s.session_start_time.lock().unwrap() = Some(chrono::Utc::now().to_rfc3339());
                                        s.usage.lock().unwrap().requests += 1;
                                        state.save_sessions();
                                        let _ = sender.send(txt(serde_json::json!({
                                            "type": format!("{}_started", assistant),
                                            "sessionId": s.id
                                        }))).await;
                                    }
                                    Err(e) => {
                                        let _ = sender.send(txt(serde_json::json!({
                                            "type": "error",
                                            "message": format!("Failed to start {}: {}", assistant, e)
                                        }))).await;
                                    }
                                }
                                }
                            }
                            "input" => {
                                let s = ensure_joined(&state, &email, &mut joined, &mut rx, &mut sender).await;
                                {
                                    let data = v.get("data").and_then(|d| d.as_str()).unwrap_or("");
                                    let clean = strip_ansi(data);
                                    if !clean.trim().is_empty() && clean.trim() != "\r" {
                                        let mut c = s.conversation.lock().unwrap();
                                        c.push_back(clean);
                                        while c.len() > 24 {
                                            c.pop_front();
                                        }
                                    }
                                    let mut guard = s.ctl.lock().unwrap();
                                    if let Some(w) = guard.writer.as_mut() {
                                        let _ = w.write_all(data.as_bytes());
                                        let _ = w.flush();
                                    }
                                }
                            }
                            "resize" => {
                                let s = ensure_joined(&state, &email, &mut joined, &mut rx, &mut sender).await;
                                {
                                    let cols = v.get("cols").and_then(|c| c.as_u64()).unwrap_or(120) as u16;
                                    let rows = v.get("rows").and_then(|c| c.as_u64()).unwrap_or(30) as u16;
                                    let mut ctl = s.ctl.lock().unwrap();
                                    ctl.cols = cols;
                                    ctl.rows = rows;
                                    if let Some(m) = ctl.master.as_mut() {
                                        let _ = m.resize(portable_pty::PtySize {
                                            cols,
                                            rows,
                                            ..Default::default()
                                        });
                                    }
                                }
                            }
                            "stop" => {
                                if let Some(s) = joined.clone() {
                                    s.active.store(false, std::sync::atomic::Ordering::SeqCst);
                                    {
                                        let mut ctl = s.ctl.lock().unwrap();
                                        if let Some(c) = ctl.child.as_mut() {
                                            let _ = c.kill();
                                        }
                                        ctl.writer = None;
                                        ctl.master = None;
                                        ctl.child = None;
                                    }
                                    auto_name(state.clone(), s.clone());
                                    let agent = s.agent.lock().unwrap().clone().unwrap_or_else(|| "claude".into());
                                    let _ = sender.send(txt(serde_json::json!({
                                        "type": format!("{}_stopped", agent),
                                        "sessionId": s.id
                                    }))).await;
                                }
                            }
                            "ping" => {
                                let _ = sender.send(txt(serde_json::json!({ "type": "pong" }))).await;
                            }
                            "get_usage" => {
                                if let Some(s) = joined.clone() {
                                    let u = s.usage.lock().unwrap().clone();
                                    let _ = sender.send(txt(serde_json::json!({
                                        "type": "usage_update",
                                        "sessionStats": {
                                            "requests": u.requests,
                                            "inputTokens": u.input_tokens,
                                            "outputTokens": u.output_tokens,
                                            "cacheCreationTokens": 0,
                                            "cacheReadTokens": 0,
                                            "totalTokens": u.input_tokens + u.output_tokens,
                                            "totalCost": u.total_cost,
                                            "sessionStartTime": s.session_start_time.lock().unwrap().clone(),
                                        },
                                        "dailyStats": null,
                                        "sessionTimer": null,
                                        "analytics": null,
                                        "burnRate": null,
                                        "plan": "max20",
                                        "limits": null,
                                    }))).await;
                                }
                            }
                            other => {
                                let _ = sender.send(txt(serde_json::json!({
                                    "type": "error",
                                    "message": format!("Unknown message type: {}", other)
                                }))).await;
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
            chunk = async {
                match rx.as_mut() {
                    Some(r) => r.recv().await.ok(),
                    None => std::future::pending::<Option<String>>().await,
                }
            } => {
                if let Some(chunk) = chunk {
                    eprintln!("[ws-rx] chunk: {}", &chunk.chars().take(48).collect::<String>());
                    if let Some(rest) = chunk.strip_prefix("__exit__") {
                        let code: i32 = rest.parse().unwrap_or(-1);
                        if let Some(s) = joined.clone() {
                            let agent = s.agent.lock().unwrap().clone().unwrap_or_else(|| "claude".into());
                            let _ = sender.send(txt(serde_json::json!({
                                "type": "exit", "code": code, "signal": null
                            }))).await;
                            let _ = sender.send(txt(serde_json::json!({
                                "type": format!("{}_stopped", agent),
                                "sessionId": s.id
                            }))).await;
                            s.active.store(false, std::sync::atomic::Ordering::SeqCst);
                            state.save_sessions();
                        }
                    } else if chunk.starts_with("{\"type\":\"session_renamed\"") {
                        eprintln!("[ws] forwarding rename to client");
                        let _ = sender
                            .send(txt(serde_json::from_str::<serde_json::Value>(&chunk).unwrap_or_else(|_| {
                                serde_json::json!({ "type": "output", "data": chunk })
                            })))
                            .await;
                    } else {
                        if let Some(s) = joined.clone() {
                            let mut buf = s.buffer.lock().unwrap();
                            buf.push_back(chunk.clone());
                            if buf.len() > 100 {
                                buf.pop_front();
                            }
                            drop(buf);
                            let clean = strip_ansi(&chunk);
                            if !clean.trim().is_empty() {
                                let mut c = s.conversation.lock().unwrap();
                                c.push_back(clean);
                                while c.len() > 24 {
                                    c.pop_front();
                                }
                            }
                            if !s.named_once.swap(true, std::sync::atomic::Ordering::SeqCst) {
                                auto_name(state.clone(), s.clone());
                            }
                        }
                        let _ = sender.send(txt(serde_json::json!({
                            "type": "output", "data": chunk
                        }))).await;
                    }
                }
            }
        }
    }
}