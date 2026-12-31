mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "tissue-accounts-e2e-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp dir");
        let scratch = Self { root };
        scratch.git(&["init", "--quiet"]);
        scratch.git(&["config", "user.email", "e2e@tissue.test"]);
        scratch.git(&["config", "user.name", "e2e"]);
        let out = scratch.tissue(&["init"]);
        assert!(out.status.success(), "tissue init failed: {out:?}");
        scratch
    }

    fn tissue(&self, args: &[&str]) -> Output {
        self.tissue_with_env(args, &[])
    }

    fn tissue_with_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let exe: PathBuf = env!("CARGO_BIN_EXE_tissue").into();
        let mut cmd = Command::new(exe);
        cmd.args(args).current_dir(&self.root).env_remove("EDITOR");
        for (key, value) in env {
            cmd.env(key, value);
        }
        common::output(&mut cmd, common::default_timeout()).expect("run tissue binary")
    }

    fn add_account(&self, username: &str, password: &str) {
        let out = self.tissue_with_env(
            &["account", "add", username, "--actor", "human:tester"],
            &[("TISSUE_ACCOUNT_PASSWORD", password)],
        );
        assert!(out.status.success(), "account add failed: {out:?}");
    }

    fn issue_token(&self, label: &str) -> String {
        let out = self.tissue(&["token", "issue", "--label", label]);
        assert!(out.status.success(), "token issue failed: {out:?}");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("token: "))
            .expect("token secret in stdout")
            .to_string()
    }

    fn git(&self, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(&self.root);
        let out = common::output(&mut cmd, common::default_timeout()).expect("run git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn commit_count(&self) -> usize {
        self.git(&["rev-list", "--count", "HEAD"])
            .trim()
            .parse()
            .expect("commit count")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Server {
    child: common::GuardedChild,
    addr: SocketAddr,
}

impl Server {
    fn stop(self) -> Vec<u8> {
        let (_, _, stderr) = self.child.kill_and_collect().expect("stop tissue serve");
        stderr
    }
}

fn start_server(repo: &Scratch, env: &[(&str, &str)]) -> Server {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("reserve port");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let exe: PathBuf = env!("CARGO_BIN_EXE_tissue").into();
    let mut cmd = Command::new(exe);
    cmd.args(["serve", "--port", &port.to_string()])
        .current_dir(&repo.root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        cmd.env(key, value);
    }
    let mut child = common::spawn(&mut cmd).expect("spawn tissue serve");
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    for _ in 0..100 {
        if TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(50)).is_ok() {
            return Server { child, addr };
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.kill_group();
    let _ = child.wait();
    panic!("server did not come up on {addr}");
}

struct Response {
    status: String,
    headers: String,
    body: String,
}

fn http(addr: &SocketAddr, request: &str) -> Response {
    let mut last_err = None;
    for attempt in 0..10 {
        match http_once(addr, request) {
            Ok(response) => return response,
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(25 * (attempt + 1)));
            }
        }
    }
    panic!("request failed after retries: {last_err:?}");
}

fn http_once(addr: &SocketAddr, request: &str) -> Result<Response, String> {
    let mut stream = TcpStream::connect(addr).map_err(|e| format!("connect: {e}"))?;
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("write request: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut status = String::new();
    reader
        .read_line(&mut status)
        .map_err(|e| format!("read status: {e}"))?;
    if status.is_empty() {
        return Err("empty status line".to_string());
    }
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("read header: {e}"))?;
        if line.trim().is_empty() {
            break;
        }
        headers.push_str(&line);
    }
    let mut body = String::new();
    reader
        .read_to_string(&mut body)
        .map_err(|e| format!("read body: {e}"))?;
    Ok(Response {
        status,
        headers,
        body,
    })
}

fn request(
    method: &str,
    path: &str,
    body: &str,
    cookie: Option<&str>,
    csrf: Option<&str>,
    bearer: Option<&str>,
) -> String {
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
    if let Some(cookie) = cookie {
        request.push_str(&format!("Cookie: {cookie}\r\n"));
    }
    if let Some(csrf) = csrf {
        request.push_str(&format!("X-CSRF-Token: {csrf}\r\n"));
    }
    if let Some(bearer) = bearer {
        request.push_str(&format!("Authorization: Bearer {bearer}\r\n"));
    }
    if matches!(method, "POST" | "PUT") {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("Connection: close\r\n\r\n");
    request.push_str(body);
    request
}

fn header<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim().eq_ignore_ascii_case(name) {
            Some(value.trim())
        } else {
            None
        }
    })
}

fn json_body(response: &Response) -> serde_json::Value {
    serde_json::from_str(&response.body).expect("JSON response body")
}

#[test]
fn account_cli_audit_and_secret_boundaries_276() {
    let repo = Scratch::new("cli");
    repo.git(&["add", ".gitignore"]);
    std::fs::write(
        repo.root.join(".gitignore"),
        ".tissue/secrets.yml\n**/*.tmp\n",
    )
    .unwrap();
    repo.git(&["add", ".gitignore"]);
    repo.git(&["commit", "-m", "test: remove account ignore entries"]);
    let before = repo.commit_count();
    let password = "correct horse battery";
    let out = repo.tissue_with_env(
        &["account", "add", "alice", "--actor", "human:tester"],
        &[("TISSUE_ACCOUNT_PASSWORD", password)],
    );
    assert!(out.status.success(), "account add: {out:?}");
    assert_eq!(repo.commit_count(), before + 2);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains(password) && !stderr.contains(password));
    let gitignore = std::fs::read_to_string(repo.root.join(".gitignore")).unwrap();
    for entry in [
        ".tissue/secrets.yml",
        ".tissue/accounts.yml",
        ".tissue/sessions.yml",
        "**/*.tmp",
    ] {
        assert!(gitignore.lines().any(|line| line == entry), "{gitignore}");
    }
    let accounts = std::fs::read_to_string(repo.root.join(".tissue/accounts.yml")).unwrap();
    assert!(accounts.contains("$argon2id$"), "{accounts}");
    assert!(!accounts.contains(password), "{accounts}");
    let tracked = repo.git(&["ls-files"]);
    assert!(!tracked.contains(".tissue/accounts.yml"), "{tracked}");
    assert!(!tracked.contains(".tissue/sessions.yml"), "{tracked}");
    assert!(!tracked.contains(".tissue/secrets.yml"), "{tracked}");
    let log = repo.git(&["log", "-1", "--format=%an <%ae> %s"]);
    assert!(log.contains("human:tester"), "{log}");
    assert!(log.contains("account add: alice"), "{log}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(repo.root.join(".tissue/accounts.yml"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    let out = repo.tissue(&["account", "list"]);
    assert!(out.status.success(), "account list: {out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("alice"), "{stdout}");
    assert!(!stdout.contains("$argon2"), "{stdout}");

    let out = repo.tissue_with_env(
        &["account", "passwd", "alice", "--actor", "human:tester"],
        &[("TISSUE_ACCOUNT_PASSWORD", "new correct horse")],
    );
    assert!(out.status.success(), "account passwd: {out:?}");
    assert!(repo
        .git(&["log", "-1", "--format=%s"])
        .contains("account passwd: alice"));
    let out = repo.tissue(&["account", "remove", "alice", "--actor", "human:tester"]);
    assert!(out.status.success(), "account remove: {out:?}");
    assert!(repo
        .git(&["log", "-1", "--format=%s"])
        .contains("account remove: alice"));
    let out = repo.tissue(&["account", "list"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("no accounts"));
}

#[test]
fn pre_account_behavior_is_unchanged_276() {
    let repo = Scratch::new("pre-account");
    let server = start_server(&repo, &[]);
    let response = http(
        &server.addr,
        &request("GET", "/api/issues", "", None, None, None),
    );
    assert!(response.status.contains("200"), "{}", response.status);
    let response = http(
        &server.addr,
        &request("GET", "/api/me", "", None, None, None),
    );
    assert!(response.status.contains("200"));
    let body = json_body(&response);
    assert_eq!(body["authenticated"], false);
    assert_eq!(body["accounts_enabled"], false);
    let response = http(
        &server.addr,
        &request(
            "POST",
            "/api/issues",
            r#"{"id":"IAM-1","title":"no auth"}"#,
            None,
            None,
            None,
        ),
    );
    assert!(response.status.contains("503"), "{}", response.status);
}

#[test]
fn login_session_csrf_logout_and_bearer_flow_276() {
    let repo = Scratch::new("flow");
    let password = "correct horse battery";
    repo.add_account("alice", password);
    let agent_token = repo.issue_token("agent:test");
    let server = start_server(&repo, &[]);
    let addr = server.addr;

    let response = http(&addr, &request("GET", "/api/issues", "", None, None, None));
    assert!(response.status.contains("401"), "{}", response.status);
    let response = http(&addr, &request("GET", "/api/meta", "", None, None, None));
    assert!(response.status.contains("200"), "{}", response.status);
    let response = http(&addr, &request("GET", "/api/me", "", None, None, None));
    assert_eq!(json_body(&response)["authenticated"], false);
    assert_eq!(json_body(&response)["accounts_enabled"], true);

    let login = http(
        &addr,
        &request(
            "POST",
            "/api/login",
            &format!(r#"{{"username":"alice","password":"{password}"}}"#),
            None,
            None,
            None,
        ),
    );
    assert!(login.status.contains("200"), "{}", login.body);
    let set_cookie = header(&login.headers, "set-cookie").expect("session cookie");
    assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
    assert!(set_cookie.contains("Secure"), "{set_cookie}");
    assert!(set_cookie.contains("SameSite=Strict"), "{set_cookie}");
    let cookie = set_cookie.split(';').next().unwrap().to_string();
    let session_id = cookie
        .strip_prefix("tissue_session=")
        .expect("session cookie name")
        .to_string();
    let login_body = json_body(&login);
    let first_csrf = login_body["csrf_token"].as_str().unwrap().to_string();
    assert_eq!(login_body["username"], "alice");

    let me = http(
        &addr,
        &request("GET", "/api/me", "", Some(&cookie), None, None),
    );
    assert!(me.status.contains("200"), "{}", me.body);
    let me_body = json_body(&me);
    assert_eq!(me_body["authenticated"], true);
    assert_eq!(me_body["username"], "alice");
    let csrf = me_body["csrf_token"].as_str().unwrap().to_string();

    let response = http(
        &addr,
        &request("GET", "/api/issues", "", Some(&cookie), None, None),
    );
    assert!(response.status.contains("200"), "{}", response.status);
    let create_body = r#"{"id":"IAM-1","title":"session create"}"#;
    let response = http(
        &addr,
        &request(
            "POST",
            "/api/issues",
            create_body,
            Some(&cookie),
            None,
            None,
        ),
    );
    assert!(response.status.contains("403"), "{}", response.status);
    let response = http(
        &addr,
        &request(
            "POST",
            "/api/issues",
            create_body,
            Some(&cookie),
            Some("wrong-csrf"),
            None,
        ),
    );
    assert!(response.status.contains("403"), "{}", response.status);
    let response = http(
        &addr,
        &request(
            "POST",
            "/api/issues",
            create_body,
            Some(&cookie),
            Some(&csrf),
            None,
        ),
    );
    assert!(response.status.contains("201"), "{}", response.body);
    assert!(repo
        .git(&["log", "-1", "--format=%an"])
        .contains("human:alice"));

    let response = http(
        &addr,
        &request(
            "POST",
            "/api/issues",
            r#"{"id":"IAM-2","title":"agent create"}"#,
            None,
            None,
            Some(&agent_token),
        ),
    );
    assert!(response.status.contains("201"), "{}", response.body);
    let response = http(
        &addr,
        &request("GET", "/api/issues", "", None, None, Some(&agent_token)),
    );
    assert!(response.status.contains("200"), "{}", response.status);

    let response = http(
        &addr,
        &request("POST", "/api/logout", "{}", Some(&cookie), None, None),
    );
    assert!(response.status.contains("403"), "{}", response.status);
    let response = http(
        &addr,
        &request(
            "POST",
            "/api/logout",
            "{}",
            Some(&cookie),
            Some(&csrf),
            None,
        ),
    );
    assert!(response.status.contains("200"), "{}", response.body);
    assert!(header(&response.headers, "set-cookie")
        .unwrap()
        .contains("Max-Age=0"));
    let response = http(
        &addr,
        &request("GET", "/api/issues", "", Some(&cookie), None, None),
    );
    assert!(response.status.contains("401"), "{}", response.status);

    let logs = String::from_utf8_lossy(&server.stop()).into_owned();
    assert!(logs.contains("event=login_ok"), "{logs}");
    assert!(logs.contains("event=logout"), "{logs}");
    assert!(!logs.contains(password), "{logs}");
    assert!(!logs.contains(&session_id), "{logs}");
    assert!(!logs.contains(&first_csrf), "{logs}");
    assert!(!logs.contains(&csrf), "{logs}");
    assert!(!logs.contains(&agent_token), "{logs}");
}

#[test]
fn account_only_auth_enables_writes_without_bearer_276() {
    let repo = Scratch::new("account-only");
    repo.add_account("alice", "correct horse battery");
    let server = start_server(&repo, &[]);
    let addr = server.addr;
    let login = http(
        &addr,
        &request(
            "POST",
            "/api/login",
            r#"{"username":"alice","password":"correct horse battery"}"#,
            None,
            None,
            None,
        ),
    );
    assert!(login.status.contains("200"), "{}", login.body);
    let cookie = header(&login.headers, "set-cookie")
        .and_then(|value| value.split(';').next())
        .unwrap()
        .to_string();
    let csrf = json_body(&login)["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();
    let response = http(
        &addr,
        &request(
            "POST",
            "/api/issues",
            r#"{"id":"IAM-1","title":"account only"}"#,
            Some(&cookie),
            Some(&csrf),
            None,
        ),
    );
    assert!(response.status.contains("201"), "{}", response.body);
    let logs = String::from_utf8_lossy(&server.stop()).into_owned();
    assert!(!logs.contains("read-only until one is set"), "{logs}");
}

#[test]
fn login_failures_are_generic_and_locked_out_276() {
    let repo = Scratch::new("lockout");
    repo.add_account("alice", "correct horse battery");
    let server = start_server(
        &repo,
        &[
            ("TISSUE_LOGIN_MAX_FAILURES", "1"),
            ("TISSUE_LOGIN_WINDOW_SECS", "60"),
        ],
    );
    let addr = server.addr;
    let unknown = http(
        &addr,
        &request(
            "POST",
            "/api/login",
            r#"{"username":"nobody","password":"bad-password"}"#,
            None,
            None,
            None,
        ),
    );
    assert!(unknown.status.contains("401"), "{}", unknown.status);
    let wrong = http(
        &addr,
        &request(
            "POST",
            "/api/login",
            r#"{"username":"alice","password":"bad-password"}"#,
            None,
            None,
            None,
        ),
    );
    assert!(wrong.status.contains("401"), "{}", wrong.status);
    assert_eq!(unknown.body, wrong.body);
    assert!(wrong.body.contains("invalid username or password"));
    let limited = http(
        &addr,
        &request(
            "POST",
            "/api/login",
            r#"{"username":"alice","password":"bad-password"}"#,
            None,
            None,
            None,
        ),
    );
    assert!(limited.status.contains("429"), "{}", limited.status);
    assert!(header(&limited.headers, "retry-after").is_some());
    let logs = String::from_utf8_lossy(&server.stop()).into_owned();
    assert!(logs.contains("event=login_failure"), "{logs}");
    assert!(logs.contains("event=login_lockout"), "{logs}");
    assert!(!logs.contains("bad-password"), "{logs}");
    assert!(!logs.contains("$argon2"), "{logs}");
}

#[test]
fn binary_only_serve_starts_and_creates_sessions_without_git_276() {
    let repo = Scratch::new("no-git");
    let password = "correct horse battery";
    let empty_path = repo.root.join("empty-path");
    std::fs::create_dir(&empty_path).unwrap();
    let path_env = [("PATH", empty_path.to_str().unwrap())];
    let server = start_server(&repo, &path_env);
    let addr = server.addr;
    let index = http(&addr, &request("GET", "/", "", None, None, None));
    assert!(index.status.contains("200"), "{}", index.status);
    let me = http(&addr, &request("GET", "/api/me", "", None, None, None));
    assert!(me.status.contains("200"), "{}", me.body);
    assert_eq!(json_body(&me)["authenticated"], false);
    assert_eq!(json_body(&me)["accounts_enabled"], false);
    let logs = String::from_utf8_lossy(&server.stop()).into_owned();
    assert!(!logs.contains("git CLI not found"), "{logs}");

    repo.add_account("alice", password);
    let server = start_server(&repo, &path_env);
    let addr = server.addr;
    let login = http(
        &addr,
        &request(
            "POST",
            "/api/login",
            r#"{"username":"alice","password":"correct horse battery"}"#,
            None,
            None,
            None,
        ),
    );
    assert!(login.status.contains("200"), "{}", login.body);
    let cookie = header(&login.headers, "set-cookie")
        .and_then(|value| value.split(';').next())
        .unwrap()
        .to_string();
    let session_id = cookie
        .strip_prefix("tissue_session=")
        .expect("session cookie");
    let me = http(
        &addr,
        &request("GET", "/api/me", "", Some(&cookie), None, None),
    );
    assert!(me.status.contains("200"), "{}", me.body);
    assert_eq!(json_body(&me)["authenticated"], true);
    let issues = http(
        &addr,
        &request("GET", "/api/issues", "", Some(&cookie), None, None),
    );
    assert!(issues.status.contains("200"), "{}", issues.body);

    let logs = String::from_utf8_lossy(&server.stop()).into_owned();
    assert!(!logs.contains("git CLI not found"), "{logs}");
    assert!(!logs.contains(password), "{logs}");
    assert!(!logs.contains(session_id), "{logs}");
    let sessions = std::fs::read_to_string(repo.root.join(".tissue/sessions.yml")).unwrap();
    assert!(sessions.contains("id_sha256"), "{sessions}");
    assert!(!sessions.contains(session_id), "{sessions}");
}

#[test]
fn fresh_init_writes_auth_gitignore_and_passes_preflight_296() {
    let repo = Scratch::new("init-preflight");
    let gitignore = std::fs::read_to_string(repo.root.join(".gitignore")).unwrap();
    for entry in tissue_core::accounts::AUTH_GITIGNORE_ENTRIES {
        assert!(gitignore.lines().any(|line| line == entry), "{gitignore}");
    }
    let preflight =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/exposure-preflight.sh");
    let mut cmd = Command::new("bash");
    cmd.arg(preflight).arg(&repo.root);
    let out = common::output(&mut cmd, common::default_timeout()).expect("run exposure preflight");
    assert!(out.status.success(), "preflight failed: {out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    for entry in tissue_core::accounts::AUTH_GITIGNORE_ENTRIES {
        assert!(stdout.contains(&format!("covers {entry}")), "{stdout}");
    }
}
