use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::git::Repo;
use crate::tokens::{constant_time_eq, generate_token, sha256_hex};

pub const SECRETS_GITIGNORE: &str = ".tissue/secrets.yml";
pub const ACCOUNTS_GITIGNORE: &str = ".tissue/accounts.yml";
pub const SESSIONS_GITIGNORE: &str = ".tissue/sessions.yml";
pub const TMP_GITIGNORE: &str = "**/*.tmp";
pub const AUTH_GITIGNORE_ENTRIES: [&str; 4] = [
    SECRETS_GITIGNORE,
    ACCOUNTS_GITIGNORE,
    SESSIONS_GITIGNORE,
    TMP_GITIGNORE,
];
pub const DEFAULT_SESSION_IDLE_SECS: u64 = 8 * 60 * 60;
pub const DEFAULT_SESSION_ABSOLUTE_SECS: u64 = 24 * 60 * 60;
pub const DEFAULT_SESSION_MAX: usize = 64;
const MAX_CSRF_PER_SESSION: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountInfo {
    pub username: String,
    pub created: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AccountRecord {
    username: String,
    password: String,
    created: String,
}

#[derive(Default, Serialize, Deserialize)]
struct AccountsFile {
    #[serde(default)]
    accounts: Vec<AccountRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionRecord {
    id_sha256: String,
    username: String,
    csrf_sha256: Vec<String>,
    created_unix: u64,
    last_seen_unix: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct SessionsFile {
    #[serde(default)]
    sessions: Vec<SessionRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSecrets {
    pub id: String,
    pub csrf_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionView {
    pub username: String,
    pub id_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMe {
    pub username: String,
    pub csrf_token: String,
}

#[derive(Clone)]
pub struct AccountStore {
    repo: Repo,
}

#[derive(Default)]
struct SessionState {
    loaded: bool,
    sessions: Vec<SessionRecord>,
}

#[derive(Clone)]
pub struct SessionStore {
    repo: Repo,
    state: Arc<Mutex<SessionState>>,
    idle_secs: u64,
    absolute_secs: u64,
    max_sessions: usize,
}

pub fn accounts_path(repo_root: &Path) -> PathBuf {
    repo_root.join(ACCOUNTS_GITIGNORE)
}

pub fn sessions_path(repo_root: &Path) -> PathBuf {
    repo_root.join(SESSIONS_GITIGNORE)
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn missing_auth_gitignore_entries(repo_root: &Path) -> Result<Vec<&'static str>, String> {
    let text = match std::fs::read_to_string(repo_root.join(".gitignore")) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("reading .gitignore: {e}")),
    };
    Ok(AUTH_GITIGNORE_ENTRIES
        .into_iter()
        .filter(|entry| !text.lines().any(|line| line.trim() == *entry))
        .collect())
}

pub fn ensure_auth_gitignore(repo_root: &Path) -> Result<(), String> {
    let missing = missing_auth_gitignore_entries(repo_root)?;
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "missing required .gitignore entries: {} — run tissue account add to converge them",
            missing.join(", ")
        ))
    }
}

fn read_yaml<T: DeserializeOwned + Default>(path: &Path) -> Result<T, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    serde_yaml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))
}

fn atomic_write_yaml<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("invalid secret path {}", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid secret path {}", path.display()))?;
    let tmp = parent.join(format!(".{name}.tmp"));
    let result = (|| {
        let content = serde_yaml::to_string(value)
            .map_err(|e| format!("serializing {}: {e}", path.display()))?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
        std::io::Write::write_all(&mut file, content.as_bytes())
            .map_err(|e| format!("writing {}: {e}", tmp.display()))?;
        file.sync_all()
            .map_err(|e| format!("syncing {}: {e}", tmp.display()))?;
        drop(file);
        std::fs::rename(&tmp, path)
            .map_err(|e| format!("renaming {} to {}: {e}", tmp.display(), path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("chmod {}: {e}", path.display()))?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn valid_username(username: &str) -> bool {
    !username.is_empty()
        && username.len() <= 64
        && username
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn validate_password(password: &str) -> Result<(), String> {
    if password.is_empty() {
        return Err("password must not be empty".to_string());
    }
    if password.len() > 1024 {
        return Err("password must be at most 1024 bytes".to_string());
    }
    if password.chars().any(char::is_control) {
        return Err("password must not contain control characters".to_string());
    }
    Ok(())
}

fn hash_password(password: &str) -> Result<String, String> {
    let random = generate_token()?;
    let salt = SaltString::encode_b64(&random.as_bytes()[..16])
        .map_err(|e| format!("argon2id salt generation failed: {e}"))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|e| format!("argon2id hashing failed: {e}"))
}

fn verify_password(password: &str, stored: &str) -> Result<bool, String> {
    let parsed =
        PasswordHash::new(stored).map_err(|e| format!("invalid stored argon2id hash: {e}"))?;
    if parsed.algorithm != Algorithm::Argon2id.into() {
        return Ok(false);
    }
    Ok(Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok())
}

fn dummy_verify(password: &str) {
    if let Ok(salt) = SaltString::encode_b64(b"tissue-dummy-salt") {
        let _ = Argon2::default().hash_password(password.as_bytes(), &salt);
    }
}

impl AccountStore {
    pub fn new(repo: Repo) -> Self {
        Self { repo }
    }

    pub fn list(&self) -> Result<Vec<AccountInfo>, String> {
        let file: AccountsFile = read_yaml(&accounts_path(self.repo.root()))?;
        Ok(file
            .accounts
            .into_iter()
            .map(|record| AccountInfo {
                username: record.username,
                created: record.created,
            })
            .collect())
    }

    pub fn accounts_enabled(&self) -> Result<bool, String> {
        Ok(!self.list()?.is_empty())
    }

    pub fn contains(&self, username: &str) -> Result<bool, String> {
        Ok(self
            .list()?
            .iter()
            .any(|account| account.username == username))
    }

    pub fn verify(&self, username: &str, password: &str) -> Result<Option<AccountInfo>, String> {
        if !valid_username(username) || password.is_empty() || password.len() > 1024 {
            dummy_verify(password);
            return Ok(None);
        }
        let file: AccountsFile = read_yaml(&accounts_path(self.repo.root()))?;
        let Some(record) = file
            .accounts
            .into_iter()
            .find(|record| record.username == username)
        else {
            dummy_verify(password);
            return Ok(None);
        };
        if !verify_password(password, &record.password)? {
            return Ok(None);
        }
        Ok(Some(AccountInfo {
            username: record.username,
            created: record.created,
        }))
    }

    pub fn add(&self, username: &str, password: &str, now: &str) -> Result<(), String> {
        if !valid_username(username) {
            return Err("invalid username: use 1-64 letters, digits, '.', '_' or '-', starting with a letter or digit".to_string());
        }
        validate_password(password)?;
        ensure_auth_gitignore(self.repo.root())?;
        let password_hash = hash_password(password)?;
        self.repo.mutate(|_| {
            let path = accounts_path(self.repo.root());
            let mut file: AccountsFile = read_yaml(&path)?;
            if file
                .accounts
                .iter()
                .any(|record| record.username == username)
            {
                return Err(format!("account `{username}` already exists"));
            }
            file.accounts.push(AccountRecord {
                username: username.to_string(),
                password: password_hash,
                created: now.to_string(),
            });
            atomic_write_yaml(&path, &file)
        })
    }

    pub fn passwd(&self, username: &str, password: &str) -> Result<(), String> {
        validate_password(password)?;
        ensure_auth_gitignore(self.repo.root())?;
        let password_hash = hash_password(password)?;
        self.repo.mutate(|_| {
            let path = accounts_path(self.repo.root());
            let mut file: AccountsFile = read_yaml(&path)?;
            let Some(record) = file
                .accounts
                .iter_mut()
                .find(|record| record.username == username)
            else {
                return Err(format!("unknown account `{username}`"));
            };
            record.password = password_hash;
            atomic_write_yaml(&path, &file)
        })
    }

    pub fn remove(&self, username: &str) -> Result<(), String> {
        ensure_auth_gitignore(self.repo.root())?;
        self.repo.mutate(|_| {
            let path = accounts_path(self.repo.root());
            let mut file: AccountsFile = read_yaml(&path)?;
            let Some(pos) = file
                .accounts
                .iter()
                .position(|record| record.username == username)
            else {
                return Err(format!("unknown account `{username}`"));
            };
            file.accounts.remove(pos);
            atomic_write_yaml(&path, &file)
        })
    }
}

impl SessionStore {
    pub fn from_env(repo: Repo) -> Self {
        let idle = env_positive("TISSUE_SESSION_IDLE_SECS", DEFAULT_SESSION_IDLE_SECS);
        let absolute = env_positive(
            "TISSUE_SESSION_ABSOLUTE_SECS",
            DEFAULT_SESSION_ABSOLUTE_SECS,
        );
        let max = env_positive("TISSUE_SESSION_MAX", DEFAULT_SESSION_MAX as u64) as usize;
        Self::with_policy(
            repo,
            Duration::from_secs(idle),
            Duration::from_secs(absolute),
            max,
        )
    }

    pub fn with_policy(
        repo: Repo,
        idle: Duration,
        absolute: Duration,
        max_sessions: usize,
    ) -> Self {
        Self {
            repo,
            state: Arc::new(Mutex::new(SessionState::default())),
            idle_secs: idle.as_secs().max(1),
            absolute_secs: absolute.as_secs().max(1),
            max_sessions: max_sessions.max(1),
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, SessionState>, String> {
        self.state
            .lock()
            .map_err(|_| "session store lock poisoned".to_string())
    }

    fn load_locked(&self, state: &mut SessionState) -> Result<(), String> {
        if state.loaded {
            return Ok(());
        }
        let file: SessionsFile = read_yaml(&sessions_path(self.repo.root()))?;
        state.sessions = file.sessions;
        state.loaded = true;
        Ok(())
    }

    fn prune_locked(&self, state: &mut SessionState, now: u64) {
        state.sessions.retain(|session| {
            now.saturating_sub(session.created_unix) < self.absolute_secs
                && now.saturating_sub(session.last_seen_unix) < self.idle_secs
        });
    }

    fn persist_locked(&self, state: &SessionState) -> Result<(), String> {
        ensure_auth_gitignore(self.repo.root())?;
        let file = SessionsFile {
            sessions: state.sessions.clone(),
        };
        self.repo
            .mutate(|_| atomic_write_yaml(&sessions_path(self.repo.root()), &file))
    }

    pub fn create_at(&self, username: &str, now: u64) -> Result<SessionSecrets, String> {
        ensure_auth_gitignore(self.repo.root())?;
        let mut state = self.lock()?;
        self.load_locked(&mut state)?;
        self.prune_locked(&mut state, now);
        if state.sessions.len() >= self.max_sessions {
            return Err("concurrent session cap reached".to_string());
        }
        let mut id = String::new();
        let mut id_sha256 = String::new();
        for _ in 0..8 {
            let candidate = generate_token()?;
            let hash = sha256_hex(candidate.as_bytes());
            if !state
                .sessions
                .iter()
                .any(|session| session.id_sha256 == hash)
            {
                id = candidate;
                id_sha256 = hash;
                break;
            }
        }
        if id.is_empty() {
            return Err("could not allocate a unique session id".to_string());
        }
        let csrf_token = generate_token()?;
        let csrf_sha256 = sha256_hex(csrf_token.as_bytes());
        state.sessions.push(SessionRecord {
            id_sha256,
            username: username.to_string(),
            csrf_sha256: vec![csrf_sha256],
            created_unix: now,
            last_seen_unix: now,
        });
        if let Err(e) = self.persist_locked(&state) {
            state.sessions.pop();
            return Err(e);
        }
        Ok(SessionSecrets { id, csrf_token })
    }

    pub fn validate_at(&self, raw_id: &str, now: u64) -> Result<Option<SessionView>, String> {
        if !valid_raw_token(raw_id) {
            return Ok(None);
        }
        let id_sha256 = sha256_hex(raw_id.as_bytes());
        let mut state = self.lock()?;
        self.load_locked(&mut state)?;
        self.prune_locked(&mut state, now);
        let Some(pos) = state
            .sessions
            .iter()
            .position(|session| session.id_sha256 == id_sha256)
        else {
            return Ok(None);
        };
        state.sessions[pos].last_seen_unix = now;
        let view = SessionView {
            username: state.sessions[pos].username.clone(),
            id_sha256,
        };
        self.persist_locked(&state)?;
        Ok(Some(view))
    }

    pub fn issue_csrf_at(&self, raw_id: &str, now: u64) -> Result<Option<SessionMe>, String> {
        if !valid_raw_token(raw_id) {
            return Ok(None);
        }
        let id_sha256 = sha256_hex(raw_id.as_bytes());
        let mut state = self.lock()?;
        self.load_locked(&mut state)?;
        self.prune_locked(&mut state, now);
        let Some(pos) = state
            .sessions
            .iter()
            .position(|session| session.id_sha256 == id_sha256)
        else {
            return Ok(None);
        };
        let csrf_token = generate_token()?;
        let csrf_sha256 = sha256_hex(csrf_token.as_bytes());
        let session = &mut state.sessions[pos];
        session.last_seen_unix = now;
        if session.csrf_sha256.len() >= MAX_CSRF_PER_SESSION {
            session.csrf_sha256.remove(0);
        }
        session.csrf_sha256.push(csrf_sha256);
        let me = SessionMe {
            username: session.username.clone(),
            csrf_token,
        };
        self.persist_locked(&state)?;
        Ok(Some(me))
    }

    pub fn verify_csrf_at(
        &self,
        id_sha256: &str,
        supplied: &str,
        now: u64,
    ) -> Result<bool, String> {
        if !valid_raw_token(supplied) {
            return Ok(false);
        }
        let supplied_hash = sha256_hex(supplied.as_bytes());
        let mut state = self.lock()?;
        self.load_locked(&mut state)?;
        self.prune_locked(&mut state, now);
        let Some(session) = state
            .sessions
            .iter()
            .find(|session| session.id_sha256 == id_sha256)
        else {
            return Ok(false);
        };
        Ok(session
            .csrf_sha256
            .iter()
            .any(|hash| constant_time_eq(hash, &supplied_hash)))
    }

    pub fn logout(&self, raw_id: &str, now: u64) -> Result<bool, String> {
        if !valid_raw_token(raw_id) {
            return Ok(false);
        }
        let id_sha256 = sha256_hex(raw_id.as_bytes());
        let mut state = self.lock()?;
        self.load_locked(&mut state)?;
        self.prune_locked(&mut state, now);
        let before = state.sessions.len();
        state
            .sessions
            .retain(|session| session.id_sha256 != id_sha256);
        let removed = state.sessions.len() != before;
        if removed {
            self.persist_locked(&state)?;
        }
        Ok(removed)
    }

    pub fn revoke_user(&self, username: &str, now: u64) -> Result<(), String> {
        let mut state = self.lock()?;
        self.load_locked(&mut state)?;
        self.prune_locked(&mut state, now);
        let before = state.sessions.len();
        state
            .sessions
            .retain(|session| session.username != username);
        if state.sessions.len() != before {
            self.persist_locked(&state)?;
        }
        Ok(())
    }
}

fn valid_raw_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn env_positive(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::Author;

    fn temp_repo(label: &str, gitignore: &str) -> (PathBuf, Repo) {
        let root = std::env::temp_dir().join(format!(
            "tissue-accounts-{label}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".tissue")).unwrap();
        let repo = Repo::init(&root).unwrap();
        std::fs::write(root.join(".gitignore"), gitignore).unwrap();
        repo.commit_all(
            &Author {
                name: "test".to_string(),
                email: "test@localhost".to_string(),
            },
            "test gitignore",
        )
        .unwrap();
        (root, repo)
    }

    fn ignored_repo(label: &str) -> (PathBuf, Repo) {
        temp_repo(
            label,
            ".tissue/secrets.yml\n.tissue/accounts.yml\n.tissue/sessions.yml\n**/*.tmp\n",
        )
    }

    #[test]
    fn account_passwords_are_argon2id_and_never_staged() {
        let (root, repo) = ignored_repo("accounts");
        let store = AccountStore::new(repo.clone());
        store
            .add("alice", "correct horse battery", "2026-12-31T00:00:00Z")
            .unwrap();
        assert!(store
            .verify("alice", "correct horse battery")
            .unwrap()
            .is_some());
        assert!(store.verify("alice", "wrong").unwrap().is_none());
        assert!(store
            .verify("nobody", "correct horse battery")
            .unwrap()
            .is_none());
        assert_eq!(store.list().unwrap()[0].username, "alice");
        let text = std::fs::read_to_string(accounts_path(&root)).unwrap();
        assert!(text.contains("$argon2id$"), "{text}");
        assert!(!text.contains("correct horse battery"), "{text}");
        assert!(repo.status_porcelain().unwrap().trim().is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(accounts_path(&root))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        store.passwd("alice", "new correct horse").unwrap();
        assert!(store
            .verify("alice", "new correct horse")
            .unwrap()
            .is_some());
        assert!(store
            .verify("alice", "correct horse battery")
            .unwrap()
            .is_none());
        store.remove("alice").unwrap();
        assert!(!store.accounts_enabled().unwrap());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn account_writes_refuse_missing_gitignore() {
        let (root, repo) = temp_repo("missing-ignore", "**/*.tmp\n");
        let store = AccountStore::new(repo);
        assert!(store.add("alice", "password", "now").is_err());
        assert!(!accounts_path(&root).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn sessions_are_hashed_persistent_and_csrf_checked() {
        let (root, repo) = ignored_repo("sessions");
        let store = SessionStore::with_policy(
            repo.clone(),
            Duration::from_secs(100),
            Duration::from_secs(1_000),
            2,
        );
        let secrets = store.create_at("alice", 1_000).unwrap();
        let view = store.validate_at(&secrets.id, 1_001).unwrap().unwrap();
        assert_eq!(view.username, "alice");
        assert!(store
            .verify_csrf_at(&view.id_sha256, &secrets.csrf_token, 1_001)
            .unwrap());
        assert!(!store.verify_csrf_at(&view.id_sha256, "x", 1_001).unwrap());
        let second = store.issue_csrf_at(&secrets.id, 1_002).unwrap().unwrap();
        assert!(store
            .verify_csrf_at(&view.id_sha256, &secrets.csrf_token, 1_002)
            .unwrap());
        assert!(store
            .verify_csrf_at(&view.id_sha256, &second.csrf_token, 1_002)
            .unwrap());
        let text = std::fs::read_to_string(sessions_path(&root)).unwrap();
        assert!(!text.contains(&secrets.id), "{text}");
        assert!(!text.contains(&secrets.csrf_token), "{text}");
        assert!(!text.contains(&second.csrf_token), "{text}");
        assert!(repo.status_porcelain().unwrap().trim().is_empty());

        let restarted = SessionStore::with_policy(
            repo,
            Duration::from_secs(100),
            Duration::from_secs(1_000),
            2,
        );
        assert!(restarted.validate_at(&secrets.id, 1_003).unwrap().is_some());
        assert!(restarted.logout(&secrets.id, 1_004).unwrap());
        assert!(restarted.validate_at(&secrets.id, 1_005).unwrap().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn sessions_enforce_idle_absolute_cap_and_csrf_bound() {
        let (root, repo) = ignored_repo("policy");
        let store = SessionStore::with_policy(
            repo.clone(),
            Duration::from_secs(10),
            Duration::from_secs(25),
            1,
        );
        let first = store.create_at("alice", 100).unwrap();
        assert!(store.create_at("bob", 101).is_err());
        assert!(store.validate_at(&first.id, 109).unwrap().is_some());
        assert!(store.validate_at(&first.id, 120).unwrap().is_none());

        let absolute =
            SessionStore::with_policy(repo, Duration::from_secs(1_000), Duration::from_secs(25), 1);
        let second = absolute.create_at("alice", 200).unwrap();
        assert!(absolute.validate_at(&second.id, 224).unwrap().is_some());
        assert!(absolute.validate_at(&second.id, 226).unwrap().is_none());

        let third = absolute.create_at("alice", 300).unwrap();
        let view = absolute.validate_at(&third.id, 300).unwrap().unwrap();
        let mut tokens = vec![third.csrf_token.clone()];
        for now in 301..=304 {
            tokens.push(
                absolute
                    .issue_csrf_at(&third.id, now)
                    .unwrap()
                    .unwrap()
                    .csrf_token,
            );
        }
        assert!(!absolute
            .verify_csrf_at(&view.id_sha256, &tokens[0], 304)
            .unwrap());
        assert!(absolute
            .verify_csrf_at(&view.id_sha256, &tokens[4], 304)
            .unwrap());
        let _ = std::fs::remove_dir_all(root);
    }
}
