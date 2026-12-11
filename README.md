# claude-code-web (Rust)

A small web UI for running coding-agent CLIs (Claude Code, Codex, Cursor/Grok)
in browser terminals. Sessions get independent PTY-backed panes with a
VS Code-style split view, per-user accounts, and an optional Docker sandbox.

## Features

- **Multi-assistant sessions** — start Claude, Codex, or the unified agent CLI
  per session; each session keeps its own terminal, working directory, and
  usage stats.
- **Split view** — drag a session tab to the right edge of the terminal to
  split into two independent panes (resizable divider, `Ctrl+\` to toggle,
  `Ctrl+1`/`Ctrl+2` to focus panes).
- **Desktop notifications** — opt-in prompt on first load; you get notified
  when a background session finishes a task or hits an error.
- **Accounts** — signup/login with cookie sessions; per-user sandbox
  workspaces (owner gets the home directory).
- **Docker sandbox** (optional) — sessions run in containers with only the
  session's project folder mounted at `/workspace`.

## Quick start

```sh
cargo build --release --target <your-target-triple>
./target/<your-target-triple>/release/ccweb   # or ccweb.exe on Windows
```

Serves on `http://0.0.0.0:8199` (override with the `PORT` env var). The UI
and static assets live in `public/`; session data is stored under
`~/.claude-code-web/`.

## Configuration

The agent CLIs need an LLM endpoint. Resolution order:

1. `CCWEB_LLM_BASE_URL` env var (e.g. `http://localhost:8890/v1`)
2. `ANTHROPIC_BASE_URL` / `ANTHROPIC_MODEL` / `ANTHROPIC_AUTH_TOKEN` in the
   `env` block of `~/.claude/settings.json`
3. Built-in default: `http://localhost:8890`

Default model: `Qwen4-35B-A3B-Abliterated` (change in `src/pty.rs`).

On first run (no accounts yet) an owner account is seeded; set
`CCWEB_OWNER_EMAIL` before that first run to choose its email — the owner's
workspace folder is derived from it. The one-time password is printed to
stdout once at seed time.

## Sandbox image

```sh
docker build -t ccweb-agent:sandbox sandbox/
# optional: docker build --build-arg LLM_BASE_URL=https://your-host/v1 -t ccweb-agent:sandbox sandbox/
```

When Docker is available, new sessions run inside `ccweb-agent:sandbox` with
only their project folder mounted; otherwise agents run natively.