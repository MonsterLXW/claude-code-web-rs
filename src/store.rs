use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const SCRYPT_N: usize = 16384;
const SCRYPT_R: usize = 8;
const SCRYPT_P: usize = 1;
const DK_LEN: usize = 64;

#[derive(Serialize, Deserialize, Clone)]
pub struct UserRec {
    pub email: String,
    pub salt: String,
    pub hash: String,
    pub role: String,
    pub workspace: String,
    pub created: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct LoginSession {
    pub email: String,
    pub created: i64,
    pub expires: i64,
}

pub struct UserStore {
    pub users: HashMap<String, UserRec>,
    pub login_sessions: HashMap<String, LoginSession>,
    pub users_file: PathBuf,
    pub sessions_file: PathBuf,
}

pub fn hash_password(password: &str, salt_hex: &str) -> String {
    // N = 2^14 = 16384, r = 8, p = 1 — matches Node's scryptSync defaults
    let params = scrypt::Params::new(
        (SCRYPT_N as f64).log2() as u8,
        SCRYPT_R as u32,
        SCRYPT_P as u32,
        DK_LEN,
    )
    .expect("valid scrypt params");
    let mut out = vec![0u8; DK_LEN];
    scrypt::scrypt(password.as_bytes(), salt_hex.as_bytes(), &params, &mut out)
        .expect("scrypt failed");
    out.iter().map(|b| format!("{:02x}", b)).collect()
}

pub fn verify_password(password: &str, salt_hex: &str, hash_hex: &str) -> bool {
    let candidate = hash_password(password, salt_hex);
    // constant-time compare
    if candidate.len() != hash_hex.len() {
        return false;
    }
    candidate
        .bytes()
        .zip(hash_hex.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

pub fn token_hash(token: &str) -> String {
    let mut h = Sha256::new();
    h.update(token.as_bytes());
    h.finalize().iter().map(|b| format!("{:02x}", b)).collect()
}

fn rand_hex(n_bytes: usize) -> String {
    let mut s = String::new();
    while s.len() < n_bytes * 2 {
        s.push_str(&uuid::Uuid::new_v4().simple().to_string());
    }
    s[..n_bytes * 2].to_string()
}

impl UserStore {
    pub fn new(data_dir: &Path) -> Self {
        let _ = fs::create_dir_all(data_dir);
        let users_file = data_dir.join("users.json");
        let sessions_file = data_dir.join("login-sessions.json");
        let users = if users_file.exists() {
            fs::read_to_string(&users_file)
                .ok()
                .and_then(|s| serde_json::from_str::<HashMap<String, UserRec>>(&s).ok())
                .unwrap_or_default()
        } else {
            HashMap::new()
        };
        let mut store = Self {
            users,
            login_sessions: fs::read_to_string(&sessions_file)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default(),
            users_file,
            sessions_file,
        };
        if store.users.is_empty() {
            store.seed_owner();
        }
        // migrate workspaces to the email-slug scheme
        let mut migrated = false;
        for u in store.users.values_mut() {
            let wanted = Self::workspace_for(&u.email);
            if u.workspace != wanted {
                let _ = fs::create_dir_all(&wanted);
                u.workspace = wanted;
                migrated = true;
            }
        }
        if migrated {
            store.save_users();
        }
        store
    }

    fn seed_owner(&mut self) {
        // Owner account email; override with CCWEB_OWNER_EMAIL before first
        // run (the workspace folder is derived from this email's slug)
        let email = std::env::var("CCWEB_OWNER_EMAIL")
            .unwrap_or_else(|_| "owner@example.com".to_string());
        let password = rand_hex(10);
        let salt = rand_hex(16);
        self.users.insert(
            email.clone(),
            UserRec {
                email: email.clone(),
                salt: salt.clone(),
                hash: hash_password(&password, &salt),
                role: "owner".into(),
                workspace: Self::workspace_for(&email),
                created: chrono::Utc::now().to_rfc3339(),
            },
        );
        let _ = fs::create_dir_all(&self.users[&email].workspace);
        self.save_users();
        println!("[ccweb] seeded owner account: {} (one-time password: {})", email, password);
    }

    pub fn workspace_for(email: &str) -> String {
        let slug: String = email
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| std::env::var("HOME").unwrap_or_else(|_| ".".into()));
        format!("{}\\{}", home, slug.trim_matches('-'))
    }

    pub fn save_users(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.users) {
            let _ = fs::write(&self.users_file, json);
        }
    }

    pub fn save_login_sessions(&self) {
        if let Ok(json) = serde_json::to_string_pretty(&self.login_sessions) {
            let _ = fs::write(&self.sessions_file, json);
        }
    }

    pub fn signup(&mut self, email: &str, password: &str) -> Result<UserRec, String> {
        let email = email.trim().to_lowercase();
        if !email.contains('@') || !email.contains('.') {
            return Err("Please enter a valid email address".into());
        }
        if self.users.contains_key(&email) {
            return Err("An account with this email already exists".into());
        }
        if password.len() < 8 {
            return Err("Password must be at least 8 characters".into());
        }
        let salt = rand_hex(16);
        let rec = UserRec {
            email: email.clone(),
            hash: hash_password(password, &salt),
            salt,
            role: "user".into(),
            workspace: Self::workspace_for(&email),
            created: chrono::Utc::now().to_rfc3339(),
        };
        let _ = fs::create_dir_all(&rec.workspace);
        self.users.insert(email.clone(), rec.clone());
        self.save_users();
        Ok(rec)
    }

    pub fn login(&mut self, email: &str, password: &str) -> Result<(String, UserRec), String> {
        let email = email.trim().to_lowercase();
        match self.users.get(&email) {
            Some(u) if verify_password(password, &u.salt, &u.hash) => {
                let token = rand_hex(32);
                let now = chrono::Utc::now().timestamp_millis();
                self.login_sessions.insert(
                    token_hash(&token),
                    LoginSession {
                        email: email.clone(),
                        created: now,
                        expires: now + 7 * 24 * 3600 * 1000,
                    },
                );
                self.save_login_sessions();
                Ok((token, u.clone()))
            }
            _ => Err("Invalid email or password".into()),
        }
    }

    pub fn logout(&mut self, token: &str) {
        self.login_sessions.remove(&token_hash(token));
        self.save_login_sessions();
    }

    pub fn user_by_token(&self, token: &str) -> Option<UserRec> {
        let s = self.login_sessions.get(&token_hash(token))?;
        if s.expires < chrono::Utc::now().timestamp_millis() {
            return None;
        }
        self.users.get(&s.email).cloned()
    }
}

