# Sandbox image for claude-code-web sessions.
# Each session runs its agent CLI inside a container with ONLY the session's
# project folder mounted at /workspace — nothing else on the host is visible.
FROM node:24-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends git curl ca-certificates bubblewrap \
 && rm -rf /var/lib/apt/lists/*

# The three agent CLIs the web UI can launch
RUN npm install -g @anthropic-ai/claude-code @openai/codex

# Run as a non-root user: Claude Code refuses --dangerously-skip-permissions
# under root, and non-root keeps session writes out of the image layer
RUN useradd -m -s /bin/bash agent && mkdir -p /workspace && chown -R agent:agent /workspace

USER agent

# Cursor/Grok unified CLI installs into the agent's home (~/.grok)
RUN curl -fsSL https://x.ai/cli/unified/install.sh | bash

# Bake the Qwen4 endpoint into grok's default config
# (override at build time: docker build --build-arg LLM_BASE_URL=https://your-host/v1)
ARG LLM_BASE_URL=http://localhost:8890/v1
RUN printf '%s\n' \
    '[models]' \
    'default = "qwen4"' \
    '' \
    '[model.qwen4]' \
    'model = "Qwen4-35B-A3B-Abliterated"' \
    "base_url = \"$LLM_BASE_URL\"" \
    'name = "Qwen4 35B (ccweb LLM)"' \
    'api_backend = "responses"' \
    'context_window = 1048576' \
    '' \
    '# the container is the trust boundary; the grok sandbox profile makes' \
    '# ~/.grok read-only so trust saves would fail inside it' \
    '[folder_trust]' \
    'enabled = false' \
    > /home/agent/.grok/config.toml

# writable bin dir so CLIs can create PATH aliases as non-root
RUN mkdir -p /home/agent/.local/bin && chown -R agent:agent /home/agent/.local

# empty admission requirements so grok's local-admission check passes
RUN touch /home/agent/.grok/requirements.toml

# keep temp files on the same filesystem as ~/.grok so grok's save-temp-then-
# rename writes (trust, config) never cross devices
RUN mkdir -p /home/agent/.grok/tmp && chown -R agent:agent /home/agent/.grok/tmp
ENV TMPDIR=/home/agent/.grok/tmp

# writable runtime dir so grok unpacks its background service without
# cross-device rename errors on every container launch
ENV GROK_AGENT_HOST_RUNTIME_DIR=/tmp/grok-runtime

# Claude Code dark theme so its prompt placeholder isn't dark-on-dark
RUN mkdir -p /home/agent/.claude && printf '{"theme":"dark"}' > /home/agent/.claude/settings.json

# grok installs to ~/.grok/bin; put it on PATH for non-login shells
ENV PATH="/home/agent/.grok/bin:/home/agent/.local/bin:$PATH"

WORKDIR /workspace