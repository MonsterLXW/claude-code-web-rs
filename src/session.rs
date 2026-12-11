use crate::pty::PtyCtl;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Usage {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_tokens: u64,
    pub total_cost: f64,
}

pub struct Session {
    pub id: String,
    pub name: Mutex<String>,
    pub created: String,
    pub last_activity: String,
    pub active: std::sync::atomic::AtomicBool,
    pub agent: Mutex<Option<String>>,
    pub owner: Option<String>,
    pub working_dir: String,
    pub buffer: Mutex<VecDeque<String>>,
    pub tx: broadcast::Sender<String>,
    pub ctl: Mutex<PtyCtl>,
    pub usage: Mutex<Usage>,
    pub session_start_time: Mutex<Option<String>>,
    pub fwd: Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub conversation: Mutex<std::collections::VecDeque<String>>,
    pub pending_ctrl: Mutex<Vec<String>>,
    pub named_once: std::sync::atomic::AtomicBool,
}

impl Session {
    pub fn new(id: String, name: String, owner: Option<String>, working_dir: String) -> Arc<Self> {
        let (tx, _) = broadcast::channel(256);
        Arc::new(Self {
            id,
            name: Mutex::new(name),
            created: chrono::Utc::now().to_rfc3339(),
            last_activity: chrono::Utc::now().to_rfc3339(),
            active: std::sync::atomic::AtomicBool::new(false),
            agent: Mutex::new(None),
            owner,
            working_dir,
            buffer: Mutex::new(VecDeque::new()),
            tx,
            ctl: Mutex::new(PtyCtl::default()),
            usage: Mutex::new(Usage::default()),
            session_start_time: Mutex::new(None),
            fwd: Mutex::new(None),
            conversation: Mutex::new(VecDeque::new()),
            pending_ctrl: Mutex::new(Vec::new()),
            named_once: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

pub struct AppState {
    pub store: Mutex<crate::store::UserStore>,
    pub sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub base_folder: PathBuf,
    pub data_dir: PathBuf,
    pub docker: bool,
    pub selected_working_dir: Mutex<HashMap<String, Option<String>>>,
    pub login_attempts: Mutex<HashMap<String, (u32, std::time::Instant)>>,
}

impl AppState {
    pub fn new(base_folder: PathBuf) -> Self {
        let data_dir = home_dir().join(".claude-code-web");
        Self {
            store: Mutex::new(crate::store::UserStore::new(&data_dir)),
            sessions: Mutex::new(HashMap::new()),
            base_folder,
            data_dir,
            docker: crate::pty::docker_available(),
            selected_working_dir: Mutex::new(HashMap::new()),
            login_attempts: Mutex::new(HashMap::new()),
        }
    }

    pub fn load_sessions(&self) {
        let file = self.data_dir.join("sessions.json");
        if let Ok(s) = fs::read_to_string(&file) {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&s) {
                if let Some(arr) = parsed.get("sessions").and_then(|v| v.as_array()) {
                    let mut map = self.sessions.lock().unwrap();
                    for v in arr {
                        let id = v.get("id").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        if id.is_empty() {
                            continue;
                        }
                        let s = Session::new(
                            id.clone(),
                            v.get("name").and_then(|v| v.as_str()).unwrap_or("Session").to_string(),
                            v.get("owner").and_then(|v| v.as_str()).map(|s| s.to_string()),
                            v.get("workingDir").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        );
                        *s.agent.lock().unwrap() = v
                            .get("agent")
                            .and_then(|a| a.as_str())
                            .map(|a| a.to_string());
                        map.insert(id, s);
                    }
                }
            }
        }
    }

    pub fn save_sessions(&self) {
        let map = self.sessions.lock().unwrap();
        let sessions: Vec<serde_json::Value> = map
            .values()
            .map(|s| {
                serde_json::json!({
                    "id": s.id,
                    "name": s.name.lock().unwrap().clone(),
                    "created": s.created,
                    "lastActivity": s.last_activity,
                    "workingDir": s.working_dir,
                    "owner": s.owner,
                    "agent": s.agent.lock().unwrap().clone(),
                    "active": false,
                    "outputBuffer": s.buffer.lock().unwrap().iter().cloned().collect::<Vec<_>>(),
                    "connections": [],
                    "sessionStartTime": s.session_start_time,
                    "sessionUsage": *s.usage.lock().unwrap(),
                })
            })
            .collect();
        drop(map);
        let json = serde_json::json!({
            "version": "1.0",
            "savedAt": chrono::Utc::now().to_rfc3339(),
            "sessions": sessions,
        });
        let _ = fs::create_dir_all(&self.data_dir);
        if let Ok(s) = serde_json::to_string_pretty(&json) {
            let _ = fs::write(self.data_dir.join("sessions.json"), s);
        }
    }

    /// Dedicated project folder inside a user's sandbox (or the app folder
    /// for owner/anonymous), git-initialized with boundary docs.
    pub fn ensure_project_dir(&self, sandbox_root: &Path, session_name: &str) -> PathBuf {
        let slug: String = session_name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let slug = {
            let t = slug.trim_matches('-');
            if t.is_empty() {
                "session".to_string()
            } else {
                t.chars().take(40).collect()
            }
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let dir = sandbox_root.join("projects").join(format!("{}-{:x}", slug, stamp));
        let _ = fs::create_dir_all(&dir);
        let _ = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&dir)
            .status();
        let boundary = "# Project boundary\n\nThis folder is a **sandboxed session workspace**. Work only inside it.\n\n\
            - Keep all files, edits, and generated artifacts inside this directory.\n\
            - Do not read, write, or reference sibling project folders or parent directories.\n\
            - Do not modify application config, account files, or credentials outside this folder.\n\
            - If you need more space, create subfolders here instead of reaching upward.\n";
        let _ = fs::write(dir.join("CLAUDE.md"), boundary);
        let _ = fs::write(dir.join("AGENTS.md"), boundary);
        dir
    }

    pub fn sandbox_root_for(&self, email: Option<&str>) -> PathBuf {
        match email {
            Some(e) => {
                let store = self.store.lock().unwrap();
                match store.users.get(e) {
                    // Owner is unrestricted: home-level, parent traversal allowed
                    Some(u) if u.role != "owner" => PathBuf::from(&u.workspace),
                    _ => home_dir(),
                }
            }
            None => home_dir(),
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}