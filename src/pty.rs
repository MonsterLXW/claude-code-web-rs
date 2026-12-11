use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::io::{Read, Write};
use tokio::sync::broadcast;

#[derive(Default)]
pub struct PtyCtl {
    pub writer: Option<Box<dyn Write + Send>>,
    pub master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    pub child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
    pub cols: u16,
    pub rows: u16,
}

pub struct SpawnedPty {
    pub ctl: PtyCtl,
}

pub fn docker_available() -> bool {
    std::process::Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn home() -> std::path::PathBuf {
    crate::session::home_dir()
}

fn sandbox_cfg_dir() -> std::path::PathBuf {
    let d = home().join(".claude-code-web").join("sandbox");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn ensure_cfg_files() {
    // app MCP config for user sessions: user's servers minus desktop-commander
    let mcp_path = sandbox_cfg_dir().join("claude-mcp.json");
    if !mcp_path.exists() {
        let mut servers = serde_json::Map::new();
        if let Ok(s) = std::fs::read_to_string(crate::session::home_dir().join(".claude.json")) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
                if let Some(m) = v.get("mcpServers").and_then(|v| v.as_object()) {
                    for (k, val) in m {
                        if k != "desktop-commander" {
                            servers.insert(k.clone(), val.clone());
                        }
                    }
                }
            }
        }
        let _ = std::fs::write(
            &mcp_path,
            serde_json::to_string_pretty(&serde_json::json!({ "mcpServers": servers })).unwrap_or_else(|_| "{}".into()),
        );
    }
    let d = sandbox_cfg_dir();
    const MODEL: &str = "Qwen4-35B-A3B-Abliterated";
    // LLM endpoint; override with CCWEB_LLM_BASE_URL (per-user overrides in
    // ~/.claude/settings.json are applied further down as well)
    let endpoint = std::env::var("CCWEB_LLM_BASE_URL")
        .unwrap_or_else(|_| "http://localhost:8890/v1".to_string());
    // Per-assistant config DIRECTORIES (mounted writable into the container so
    // the CLI can persist trust/settings; directory mounts survive rename-writes)
    let codex_dir = d.join("codex");
    let grok_dir = d.join("grok");
    let _ = std::fs::create_dir_all(&codex_dir);
    let _ = std::fs::create_dir_all(&grok_dir);
    let codex = codex_dir.join("config.toml");
    if !codex.exists() {
        let _ = std::fs::write(
            &codex,
            format!(
                "model = \"{MODEL}\"\nmodel_provider = \"qwen4-gb10\"\n\n\
                 [model_providers.qwen4-gb10]\nname = \"Qwen 4 (ccweb LLM)\"\n\
                 base_url = \"{endpoint}\"\nwire_api = \"responses\"\nrequires_openai_auth = false\n"
            ),
        );
    }
    let grok = grok_dir.join("config.toml");
    if !grok.exists() {
        let _ = std::fs::write(
            &grok,
            format!(
                "[models]\ndefault = \"qwen4\"\n\n[model.qwen4]\nmodel = \"{MODEL}\"\n\
                 base_url = \"{endpoint}\"\nname = \"Qwen4 35B (ccweb LLM)\"\n\
                 api_backend = \"responses\"\ncontext_window = 1048576\n"
            ),
        );
    }
}

fn claude_env() -> Vec<(String, String)> {
    let mut env = vec![
        ("ANTHROPIC_BASE_URL".to_string(), std::env::var("CCWEB_LLM_BASE_URL").unwrap_or_else(|_| "http://localhost:8890".to_string())),
        ("ANTHROPIC_AUTH_TOKEN".to_string(), "local".to_string()),
        ("ANTHROPIC_MODEL".to_string(), "Qwen4-35B-A3B-Abliterated".to_string()),
        ("ANTHROPIC_DEFAULT_OPUS_MODEL".to_string(), "Qwen4-35B-A3B-Abliterated".to_string()),
        ("ANTHROPIC_DEFAULT_SONNET_MODEL".to_string(), "Qwen4-35B-A3B-Abliterated".to_string()),
        ("ANTHROPIC_DEFAULT_HAIKU_MODEL".to_string(), "Qwen4-35B-A3B-Abliterated".to_string()),
    ];
    if let Ok(s) = std::fs::read_to_string(home().join(".claude").join("settings.json")) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&s) {
            if let Some(e) = v.get("env").and_then(|v| v.as_object()) {
                for (k, val) in env.iter_mut() {
                    if let Some(v) = e.get(k.as_str()).and_then(|v| v.as_str()) {
                        *val = v.to_string();
                    }
                }
            }
        }
    }
    env
}

/// Inner CLI command per assistant (shared by docker and native paths).
fn inner_args(assistant: &str, skip_permissions: bool, mcp: Option<&str>) -> Vec<String> {
    match assistant {
        "codex" => {
            if skip_permissions {
                vec!["--dangerously-bypass-approvals-and-sandbox".into()]
            } else {
                vec!["-s".into(), "workspace-write".into()]
            }
        }
        "agent" => vec!["--sandbox".into(), "enabled".into()],
        _ => {
            let mut v = if skip_permissions {
                vec!["--dangerously-skip-permissions".into()]
            } else {
                vec!["--permission-mode".into(), "acceptEdits".into()]
            };
            // user sessions get a curated MCP config (no desktop-commander,
            // whose process tools can kill apps like Discord)
            if let Some(mcp) = mcp {
                v.push("--strict-mcp-config".into());
                v.push("--mcp-config".into());
                v.push(mcp.into());
            }
            v
        }
    }
}

fn cli_name(assistant: &str) -> &'static str {
    match assistant {
        "codex" => "codex",
        "agent" => "agent",
        _ => "claude",
    }
}

/// Spawn the agent CLI for `assistant` ("claude" | "codex" | "agent") inside a
/// Docker container sandbox when Docker is available, else natively.
pub fn spawn_agent(
    assistant: &str,
    working_dir: &str,
    user: &str,
    owner: bool,
    cols: u16,
    rows: u16,
    skip_permissions: bool,
    tx: broadcast::Sender<String>,
) -> Result<SpawnedPty, String> {
    let slug: String = user
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    ensure_cfg_files();

    // Owner sessions run natively on the host filesystem; regular users get
    // the Docker container sandbox
    let (prog, args): (String, Vec<String>) = if docker_available() && !owner {
        let mount = working_dir.replace('\\', "/");
        let mut a = vec![
            "run".to_string(),
            "-it".to_string(),
            "--rm".to_string(),
            // resource caps so one runaway agent can't starve the host
            "--memory".to_string(),
            "2g".to_string(),
            "--cpus".to_string(),
            "2".to_string(),
            // allow the agent's own sandbox (bubblewrap namespaces) inside
            // the container; the mount below is still the only host access
            "--security-opt".to_string(),
            "apparmor=unconfined".to_string(),
            "--security-opt".to_string(),
            "seccomp=unconfined".to_string(),
            "-w".to_string(),
            "/workspace".to_string(),
            "-v".to_string(),
            format!("{}:/workspace", mount),
        ];
        match assistant {
            "codex" => {
                // per-user writable dir: Codex persists project trust + config
                let cfg = sandbox_cfg_dir().join(format!("codex-{}", slug));
                let _ = std::fs::create_dir_all(&cfg);
                let cfg_file = cfg.join("config.toml");
                if !cfg_file.exists() {
                    let endpoint = std::env::var("CCWEB_LLM_BASE_URL")
                        .unwrap_or_else(|_| "http://localhost:8890/v1".to_string());
                    let _ = std::fs::write(
                        &cfg_file,
                        format!("model = \"Qwen4-35B-A3B-Abliterated\"\nmodel_provider = \"qwen4-gb10\"\n\n[model_providers.qwen4-gb10]\nname = \"Qwen 4 (ccweb LLM)\"\nbase_url = \"{endpoint}\"\nwire_api = \"responses\"\nrequires_openai_auth = false\n"),
                    );
                }
                a.push("-v".into());
                a.push(format!("{}:/home/agent/.codex", cfg.display().to_string().replace('\\', "/")));
            }
            "agent" => {
                // named volume (seeded from the image) so grok's unpacked
                // runtime and config persist instead of re-unpacking every
                // container launch
                a.push("-v".into());
                a.push(format!("ccweb-grok-state-{}:/home/agent/.grok", slug));
            }
            _ => {
                for (k, v) in claude_env() {
                    a.push("-e".into());
                    a.push(format!("{}={}", k, v));
                }
                // persist Claude's whole home (/root/.claude.json lives at the
                // top level, not inside /root/.claude) so onboarding/trust and
                // config survive container restarts
                a.push("-v".into());
                a.push(format!("ccweb-claude-state-{}:/home/agent", slug));
                // curated MCP config (no desktop-commander) for user sessions
                let mcp = sandbox_cfg_dir().join("claude-mcp.json");
                a.push("-v".into());
                a.push(format!("{}:/home/agent/.claude/claude-mcp.json:ro", mcp.display().to_string().replace('\\', "/")));
            }
        }
        a.push("ccweb-agent:sandbox".to_string());
        a.push(cli_name(assistant).to_string());
        a.extend(inner_args(assistant, skip_permissions, Some("/home/agent/.claude/claude-mcp.json")));
        // On Windows the bare `docker` PATH entry is a shell shim, not a PE
        // executable; CreateProcessW needs docker.exe
        let prog = if cfg!(windows) { "docker.exe" } else { "docker" };
        (prog.to_string(), a)
    } else if cfg!(windows) {
        let mcp = if owner {
            None
        } else {
            Some(sandbox_cfg_dir().join("claude-mcp.json").display().to_string())
        };
        let mut a = vec!["/c".to_string(), cli_name(assistant).to_string()];
        a.extend(inner_args(assistant, skip_permissions, mcp.as_deref()));
        ("cmd.exe".to_string(), a)
    } else {
        let mcp = if owner {
            None
        } else {
            Some(sandbox_cfg_dir().join("claude-mcp.json").display().to_string())
        };
        let mut a = vec![cli_name(assistant).to_string()];
        a.extend(inner_args(assistant, skip_permissions, mcp.as_deref()));
        (cli_name(assistant).to_string(), a[1..].to_vec())
    };

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            cols,
            rows,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;

    let mut cmd = CommandBuilder::new(&prog);
    for a in &args {
        cmd.arg(a);
    }
    cmd.cwd(working_dir);
    cmd.env("TERM", "xterm-256color");
    cmd.env("FORCE_COLOR", "1");
    cmd.env("COLORTERM", "truecolor");

    let mut child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;

    // reader thread: stream output chunks to the session broadcast
    let tx_out = tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    let _ = tx_out.send("__exit__0".to_string());
                    break;
                }
                Ok(n) => {
                    let _ = tx_out.send(String::from_utf8_lossy(&buf[..n]).to_string());
                }
                Err(_) => {
                    let _ = tx_out.send("__exit__-1".to_string());
                    break;
                }
            }
        }
    });

    Ok(SpawnedPty {
        ctl: PtyCtl {
            writer: Some(writer),
            master: Some(pair.master),
            child: Some(child),
            cols,
            rows,
        },
    })
}