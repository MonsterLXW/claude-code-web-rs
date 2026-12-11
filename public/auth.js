// Authentication module for Claude Code Web — account-based (signup/login)
class AuthManager {
    constructor() {
        // Legacy shared-token support kept for --auth mode
        this.token = sessionStorage.getItem('cc-web-token');
        this.authRequired = false;
        this.user = null;
    }

    async checkAuthStatus() {
        try {
            const response = await fetch('/auth-status', { credentials: 'same-origin' });
            if (!response.ok) throw new Error('Failed to check auth status');
            const data = await response.json();
            this.authRequired = data.authRequired;
            this.user = data.user || null;
            return data;
        } catch (error) {
            console.error('Failed to check auth status:', error);
            this.authRequired = true;
            return { authRequired: true, authenticated: false };
        }
    }

    async submitAuth(mode, email, password) {
        const response = await fetch(mode === 'signup' ? '/api/signup' : '/api/login', {
            method: 'POST',
            credentials: 'same-origin',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ email, password })
        });
        const data = await response.json().catch(() => ({}));
        if (!response.ok) {
            return { ok: false, error: data.error || 'Something went wrong' };
        }
        if (mode === 'login') {
            this.user = data.user;
        }
        return { ok: true, user: data.user };
    }

    showLoginPrompt() {
        console.log('[Auth] Showing login prompt...');

        const existingOverlay = document.getElementById('auth-overlay');
        if (existingOverlay) existingOverlay.remove();

        const overlay = document.createElement('div');
        overlay.id = 'auth-overlay';
        overlay.style.cssText = `
            position: fixed; top: 0; left: 0; right: 0; bottom: 0;
            background: var(--bg-primary, #0d1117);
            display: flex; align-items: center; justify-content: center;
            z-index: 10000;
        `;

        const card = document.createElement('div');
        card.style.cssText = `
            background: var(--bg-secondary, #161b22);
            border: 1px solid var(--border-color, #30363d);
            border-radius: 12px;
            padding: 32px;
            max-width: 400px;
            width: 90%;
            box-shadow: 0 10px 50px rgba(0, 0, 0, 0.5);
            font-family: 'Inter', system-ui, -apple-system, 'Segoe UI', Roboto, sans-serif;
        `;

        card.innerHTML = `
            <div style="display:flex; justify-content:flex-end; margin-bottom:4px;">
                <button type="button" id="auth-theme-toggle" title="Toggle theme" aria-label="Toggle theme"
                    style="background:transparent; border:1px solid var(--border-color, #30363d); border-radius:6px; padding:6px 8px; cursor:pointer; color:var(--text-secondary, #8b949e); display:flex; align-items:center;">
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4"/></svg>
                </button>
            </div>
            <h2 style="color: var(--text-primary, #f0f6fc); margin: 0 0 8px 0; display: flex; align-items: center; gap: 8px; font-size: 20px;">
                <span aria-hidden="true"><svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="#568BFF" stroke-width="2"><rect x="3" y="10" width="18" height="11" rx="2"/><path d="M7 10V7a5 5 0 0 1 10 0v3"/></svg></span>
                <span id="auth-title">Sign in</span>
            </h2>
            <p style="color: var(--text-secondary, #8b949e); margin: 0 0 20px 0; font-size: 14px;">
                Claude Code Web — each session runs in its own sandboxed workspace.
            </p>
            <div style="display: flex; gap: 8px; margin-bottom: 20px;">
                <button type="button" id="tab-login" class="auth-tab" data-active="true" style="flex:1;">Sign in</button>
                <button type="button" id="tab-signup" class="auth-tab" style="flex:1;">Create account</button>
            </div>
            <form id="auth-form">
                <div style="margin-bottom: 14px;">
                    <label for="auth-email" style="display: block; color: var(--text-secondary, #8b949e); margin-bottom: 6px; font-size: 13px;">Email</label>
                    <input type="email" id="auth-email" placeholder="you@example.com" autocomplete="email" required
                        style="width: 100%; padding: 10px 12px; background: var(--bg-primary, #0d1117); border: 1px solid var(--border-color, #30363d); border-radius: 6px; color: var(--text-primary, #f0f6fc); font-size: 14px; box-sizing: border-box;" />
                </div>
                <div style="margin-bottom: 14px;">
                    <label for="auth-password" style="display: block; color: var(--text-secondary, #8b949e); margin-bottom: 6px; font-size: 13px;">Password</label>
                    <input type="password" id="auth-password" placeholder="••••••••" autocomplete="current-password" required minlength="8"
                        style="width: 100%; padding: 10px 12px; background: var(--bg-primary, #0d1117); border: 1px solid var(--border-color, #30363d); border-radius: 6px; color: var(--text-primary, #f0f6fc); font-size: 14px; box-sizing: border-box;" />
                </div>
                <div id="auth-error" style="color: #f85149; margin-bottom: 14px; font-size: 13px; display: none;"></div>
                <button type="submit" id="auth-submit"
                    style="width: 100%; padding: 10px 16px; background: var(--accent-solid, #2E6BE6); color: #fff; border: none; border-radius: 6px; font-size: 14px; font-weight: 600; cursor: pointer;">
                    Sign in
                </button>
            </form>
        `;

        overlay.appendChild(card);
        document.body.appendChild(overlay);

        let mode = 'login';
        const titleEl = card.querySelector('#auth-title');
        const submitEl = card.querySelector('#auth-submit');
        const tabLogin = card.querySelector('#tab-login');
        const tabSignup = card.querySelector('#tab-signup');
        const passwordInput = card.querySelector('#auth-password');

        const styleTabs = () => {
            for (const [btn, m] of [[tabLogin, 'login'], [tabSignup, 'signup']]) {
                const active = mode === m;
                btn.style.cssText = `flex:1; padding: 9px 12px; border-radius: 6px; font-size: 13px; font-weight: ${active ? 600 : 500}; cursor: pointer; border: 1px solid ${active ? '#2E6BE6' : 'var(--border-color, #30363d)'}; background: ${active ? '#2E6BE6' : 'transparent'}; color: ${active ? '#FFFFFF' : 'var(--text-secondary, #8b949e)'};`;
                btn.dataset.active = active ? 'true' : 'false';
            }
            titleEl.textContent = mode === 'signup' ? 'Create your account' : 'Sign in';
            submitEl.textContent = mode === 'signup' ? 'Create account' : 'Sign in';
            passwordInput.autocomplete = mode === 'signup' ? 'new-password' : 'current-password';
        };

        card.querySelector('#auth-theme-toggle').addEventListener('click', () => {
            const root = document.documentElement;
            const nowLight = root.getAttribute('data-theme') === 'light';
            if (nowLight) root.removeAttribute('data-theme'); else root.setAttribute('data-theme', 'light');
            try { localStorage.setItem('cc-theme', nowLight ? 'dark' : 'light'); } catch {}
        });
        tabLogin.addEventListener('click', () => { mode = 'login'; styleTabs(); });
        tabSignup.addEventListener('click', () => { mode = 'signup'; styleTabs(); });
        styleTabs();

        const emailInput = card.querySelector('#auth-email');
        const errorDiv = card.querySelector('#auth-error');

        card.querySelector('#auth-form').addEventListener('submit', async (e) => {
            e.preventDefault();
            const email = emailInput.value.trim();
            const password = passwordInput.value;
            if (!email || !password) return;

            submitEl.disabled = true;
            submitEl.textContent = mode === 'signup' ? 'Creating account...' : 'Signing in...';
            errorDiv.style.display = 'none';
            emailInput.classList.remove('input-error');
            passwordInput.classList.remove('input-error');

            const result = await this.submitAuth(mode, email, password);

            if (result.ok) {
                overlay.remove();
                window.location.reload();
            } else {
                errorDiv.textContent = result.error;
                (emailInput.value ? passwordInput : emailInput).classList.add('input-error');
                errorDiv.style.display = 'block';
                submitEl.disabled = false;
                styleTabs();
                passwordInput.value = '';
                passwordInput.focus();
            }
        });

        emailInput.focus();
    }

    getAuthHeaders() {
        // Cookie sessions need no headers; legacy token mode only
        if (!this.token) return {};
        return { 'Authorization': `Bearer ${this.token}` };
    }

    getWebSocketUrl(baseUrl) {
        // Cookies are sent automatically on same-origin WS; token only for legacy mode
        if (!this.token) return baseUrl;
        const separator = baseUrl.includes('?') ? '&' : '?';
        return `${baseUrl}${separator}token=${encodeURIComponent(this.token)}`;
    }

    async logout() {
        try {
            await fetch('/api/logout', { method: 'POST', credentials: 'same-origin' });
        } catch { /* ignore */ }
        this.token = null;
        this.user = null;
        sessionStorage.removeItem('cc-web-token');
        window.location.reload();
    }

    async initialize() {
        console.log('[Auth] Initializing auth manager...');
        const status = await this.checkAuthStatus();
        console.log('[Auth] Auth status:', status);

        if (!status.authRequired) return true;

        if (status.authenticated) return true;

        // Not logged in (and no valid legacy token) - show login
        if (!this.token) {
            console.log('[Auth] No session - showing login prompt');
            this.showLoginPrompt();
            return false;
        }

        // Legacy token: verify it still works
        const valid = await this.verifyLegacyToken(this.token);
        if (!valid) {
            this.token = null;
            sessionStorage.removeItem('cc-web-token');
            this.showLoginPrompt();
            return false;
        }
        return true;
    }

    async verifyLegacyToken(token) {
        try {
            const response = await fetch('/auth-verify', {
                method: 'POST',
                credentials: 'same-origin',
                headers: {
                    'Content-Type': 'application/json',
                    'Authorization': `Bearer ${token}`
                },
                body: JSON.stringify({ token })
            });
            const data = await response.json();
            return !!data.valid;
        } catch {
            return false;
        }
    }
}

window.authManager = new AuthManager();