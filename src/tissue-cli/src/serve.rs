//! `tissue serve`: read-only, loopback-only local viewer server (#30).
//!
//! Wraps the same core scan as the CLI's `list`/`show` commands and exposes
//! a small JSON API plus static files for the GUI. GET-only, 127.0.0.1-only:
//! no mutating controls, no public exposure (AGENTS.md §5).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tissue_core::accounts::{AccountStore, SessionStore};
use tissue_core::git;
use tissue_core::human::{IssueFile, IssueStatus, ReleaseFile};
use tissue_core::state::Decision;

/// GUI assets embedded at compile time so a standalone binary serves the
/// viewer with no external files (#38 standalone path).
const GUI_INDEX_HTML_RAW: &str = include_str!("../../gui/index.html");
/// #143: the served index.html with the compiled-in version baked into the
/// footer fallback (placeholder `__TISSUE_VERSION__` replaced once).
static GUI_INDEX_HTML: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn gui_index_html() -> &'static str {
    GUI_INDEX_HTML
        .get_or_init(|| GUI_INDEX_HTML_RAW.replace("__TISSUE_VERSION__", tissue_core::VERSION))
}
const GUI_APP_JS: &str = include_str!("../../gui/app.js");
const GUI_STYLE_CSS: &str = include_str!("../../gui/style.css");

use crate::auth_limit::{AuthKey, AuthLimiter};
use crate::{issues_dir, tissue_dir};

/// Default port for the loopback viewer.
pub const DEFAULT_PORT: u16 = 7323;

/// #193 (review Finding 2): pre-auth request-size limits. All API payloads
/// are small JSON; anything bigger is hostile, not legitimate.
const DEFAULT_MAX_BODY_BYTES: u64 = 1024 * 1024; // 1 MiB
const DEFAULT_SOCKET_TIMEOUT_SECS: u64 = 30;
const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_BYTES_TOTAL: usize = 16 * 1024;
const MAX_HEADERS: usize = 100;

/// Request-body cap; overridable via env for edge cases (#193). The default
/// is 1 MiB — far above any legitimate API payload.
fn max_body_bytes() -> u64 {
    std::env::var("TISSUE_MAX_BODY_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_BODY_BYTES)
}

fn socket_timeout() -> Duration {
    let secs = std::env::var("TISSUE_SOCKET_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_SOCKET_TIMEOUT_SECS);
    Duration::from_secs(secs)
}

fn set_socket_timeouts(stream: &TcpStream, timeout: Duration) -> std::io::Result<()> {
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))
}

/// Read one line (through `\n`), capped at `cap` bytes — a client must not
/// drive an unbounded allocation with an unterminated request line or
/// header (#193). `Ok(None)` = EOF before any byte was read.
fn read_line_capped<R: BufRead>(reader: &mut R, cap: usize) -> Result<Option<String>, String> {
    let mut line = Vec::with_capacity(128);
    loop {
        let buf = reader
            .fill_buf()
            .map_err(|e| format!("reading line: {e}"))?;
        if buf.is_empty() {
            return Ok(if line.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&line).into_owned())
            });
        }
        let (take, saw_nl) = match buf.iter().position(|&b| b == b'\n') {
            Some(p) => (p + 1, true),
            None => (buf.len(), false),
        };
        if line.len() + take > cap {
            return Err(format!("line exceeds {cap}-byte limit"));
        }
        line.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if saw_nl {
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

fn releases_dir(repo: &Path) -> PathBuf {
    tissue_dir(repo).join("releases")
}

pub fn serve(
    repo: PathBuf,
    bind: IpAddr,
    port: u16,
    gui_root: PathBuf,
    project_prefix: Option<&str>,
) -> Result<(), String> {
    if !tissue_dir(&repo).is_dir() {
        return Err(format!(
            "not a tissue repository (no `{}` in {})",
            tissue_dir(&repo).display(),
            repo.display()
        ));
    }
    let grepo = tissue_core::git::Repo::open_without_cli(&repo)
        .map_err(|e| format!("opening git repo: {e}"))?;
    let accounts = AccountStore::new(grepo.clone());
    let sessions = SessionStore::from_env(grepo);
    // #277: serve stays loopback-only by default; internet exposure happens
    // exclusively through the TLS reverse proxy (deploy/install.sh --expose).
    // A non-loopback bind requires the explicit `--bind` flag and warns
    // loudly: bound to 0.0.0.0 it would bypass the proxy's TLS, rate limit,
    // and security headers.
    if !bind.is_loopback() {
        eprintln!(
            "warning: tissue serve is binding NON-LOOPBACK {bind}:{port} — this bypasses the TLS reverse proxy (deploy/install.sh --expose, #277); only use --bind behind an approved proxy setup (exposure-preflight.sh must pass)"
        );
    }
    let addr = SocketAddr::new(bind, port);
    let listener = TcpListener::bind(addr).map_err(|e| format!("binding {addr}: {e}"))?;
    // #120: with no token resolvable, GUI write actions and agent POSTs
    // 401 with no startup hint. Reads are unaffected either way.
    if !write_auth_configured(&repo) && !accounts.accounts_enabled()? {
        eprintln!(
            "note: no API token configured (tissue token issue, or TISSUE_API_TOKEN env) — the GUI and agent write API are read-only until one is set"
        );
    }
    // #282: a legacy plaintext `api_token:` line in the git-tracked config is a
    // pre-exposure finding (#278) — warn at startup; the preflight gate
    // (deploy/exposure-preflight.sh) refuses exposure while it remains.
    if tissue_core::tokens::legacy_plaintext_token(&repo).is_some() {
        eprintln!(
            "warning: legacy plaintext `api_token:` in .tissue/config.yml — run `tissue token rotate` to migrate to hash-only storage before exposing this instance"
        );
    }
    println!(
        "tissue viewer (read-only) on http://{addr}/ — repo: {}{}",
        repo.display(),
        match project_prefix {
            Some(p) => format!(" (project prefix {p})"),
            None => String::new(),
        }
    );
    println!("press Ctrl-C to stop");
    // #194: thread-per-connection with a bounded cap — one slow or hanging
    // client (e.g. a partial request, or a sync running a slow agent) must
    // not block the whole API. The codebase is blocking I/O throughout, so a
    // plain thread per connection is the right granularity. Finished threads
    // are tracked with a JoinHandle queue so the cap is accurate.
    use std::io::Write;
    const MAX_CONNECTIONS: usize = 64;
    let mut handles: std::collections::VecDeque<std::thread::JoinHandle<()>> =
        std::collections::VecDeque::new();
    let timeout = socket_timeout();
    let auth_limiter = AuthLimiter::from_env();
    for stream in listener.incoming() {
        // Reap finished handlers first so the cap reflects live work.
        while let Some(h) = handles.front() {
            if h.is_finished() {
                let _ = handles.pop_front().unwrap().join();
            } else {
                break;
            }
        }
        match stream {
            Ok(mut s) => {
                if let Err(e) = set_socket_timeouts(&s, timeout) {
                    eprintln!("warning: could not set socket timeouts: {e}");
                    continue;
                }
                if handles.len() >= MAX_CONNECTIONS {
                    let _ = s.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                }
                let repo = repo.clone();
                let gui_root = gui_root.clone();
                let prefix = project_prefix.map(|p| p.to_string());
                let auth_limiter = auth_limiter.clone();
                let accounts = accounts.clone();
                let sessions = sessions.clone();
                handles.push_back(std::thread::spawn(move || {
                    if let Err(e) = handle(
                        s,
                        &repo,
                        &gui_root,
                        prefix.as_deref(),
                        &auth_limiter,
                        &accounts,
                        &sessions,
                    ) {
                        eprintln!("warning: request failed: {e}");
                    }
                }));
            }
            Err(e) => eprintln!("warning: connection failed: {e}"),
        }
    }
    Ok(())
}

fn handle(
    mut stream: TcpStream,
    repo: &Path,
    gui_root: &Path,
    project_prefix: Option<&str>,
    auth_limiter: &AuthLimiter,
    accounts: &AccountStore,
    sessions: &SessionStore,
) -> Result<(), String> {
    let mut reader = BufReader::new(&mut stream);
    let line = match read_line_capped(&mut reader, MAX_REQUEST_LINE_BYTES) {
        Ok(Some(l)) => l,
        Ok(None) => return Ok(()),
        Err(_) => {
            return respond_json(&mut stream, 400, "{\"error\":\"request line too long\"}");
        }
    };
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    // Drain headers (until empty line) so the connection is reusable,
    // tracking Content-Length so the request body can be drained too —
    // closing with an undrained body sends a TCP RST that can destroy the
    // queued response on the client side. #193: header count and total
    // header size are bounded pre-auth.
    let mut content_length: Option<u64> = None;
    let mut chunked = false;
    let mut headers = String::new();
    let mut header_count = 0usize;
    loop {
        let h = match read_line_capped(&mut reader, MAX_HEADER_LINE_BYTES) {
            Ok(Some(h)) => h,
            Ok(None) => break,
            Err(_) => {
                return respond_json(
                    &mut stream,
                    431,
                    "{\"error\":\"request header line too long\"}",
                );
            }
        };
        if h.trim().is_empty() {
            break;
        }
        header_count += 1;
        if header_count > MAX_HEADERS || headers.len() + h.len() > MAX_HEADER_BYTES_TOTAL {
            return respond_json(
                &mut stream,
                431,
                "{\"error\":\"too many or too large request headers\"}",
            );
        }
        let lower = h.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            match v.trim().parse::<u64>() {
                Ok(n) if content_length.is_none() || content_length == Some(n) => {
                    content_length = Some(n);
                }
                _ => {
                    return respond_json(
                        &mut stream,
                        400,
                        "{\"error\":\"invalid or conflicting Content-Length\"}",
                    );
                }
            }
        }
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
        headers.push_str(&h);
    }
    // #193: never trust the header verbatim — refuse chunked outright, then
    // cap the body and reject with 413 *before* allocating; the read itself
    // stays bounded and a truncated body is a clean 400.
    if chunked {
        return respond_json(
            &mut stream,
            411,
            "{\"error\":\"chunked Transfer-Encoding not supported; send Content-Length\"}",
        );
    }
    let needs_body = matches!(method.as_str(), "POST" | "PUT");
    let content_length = match content_length {
        Some(n) => n,
        None if needs_body => {
            return respond_json(
                &mut stream,
                400,
                "{\"error\":\"missing Content-Length on POST/PUT\"}",
            );
        }
        None => 0,
    };
    let max_body = max_body_bytes();
    if content_length > max_body {
        return respond_json(
            &mut stream,
            413,
            &format!("{{\"error\":\"request body exceeds the {max_body}-byte limit\"}}"),
        );
    }
    let mut body = Vec::new();
    if content_length > 0 {
        let body_len = match usize::try_from(content_length) {
            Ok(n) => n,
            Err(_) => {
                return respond_json(&mut stream, 413, "{\"error\":\"request body too large\"}");
            }
        };
        body = vec![0u8; body_len];
        if reader.read_exact(&mut body).is_err() {
            return respond_json(&mut stream, 400, "{\"error\":\"truncated request body\"}");
        }
    }
    let query = target.split_once('?').map(|(_, q)| q.to_string());
    let path = target.split('?').next().unwrap_or("/").to_string();

    if let Some(rest) = path.strip_prefix("/api/") {
        // #212: ?q= search on reads, scoped like the serve-level --project.
        let scope = ReadScope {
            project_prefix,
            search: query.as_deref().and_then(|q| query_param(q, "q")),
        };
        let context = RouteContext {
            scope: &scope,
            auth_limiter,
            accounts,
            sessions,
        };
        return api_route(&mut stream, &method, rest, repo, &headers, &body, &context);
    }

    // Outside /api the viewer stays read-only: GET only (405 with JSON error).
    if method != "GET" {
        return respond_static_json(
            &mut stream,
            405,
            "{\"error\":\"read-only viewer: GET only\"}",
        );
    }

    static_route(&mut stream, &path, gui_root)
}

// ---------------------------------------------------------------------------
// API
// ---------------------------------------------------------------------------

/// #212: read-scoping params for /api GET routes — the serve-level
/// `--project` filter plus the `?q=` search query (parsed per request).
struct ReadScope<'a> {
    project_prefix: Option<&'a str>,
    search: Option<String>,
}

struct RouteContext<'a> {
    scope: &'a ReadScope<'a>,
    auth_limiter: &'a AuthLimiter,
    accounts: &'a AccountStore,
    sessions: &'a SessionStore,
}

/// #212: minimal query-string read for /api GETs — percent-decodes values
/// and treats '+' as space (form-style).
fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(percent_decode(v));
            }
        } else if pair == key {
            return Some(String::new());
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(h) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(h, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn api_route(
    stream: &mut TcpStream,
    method: &str,
    rest: &str,
    repo: &Path,
    headers: &str,
    body: &[u8],
    context: &RouteContext<'_>,
) -> Result<(), String> {
    let scope = context.scope;
    let auth_limiter = context.auth_limiter;
    let accounts = context.accounts;
    let rest = rest.trim_matches('/');
    let token_route = rest == "tokens" || rest.starts_with("tokens/");
    if token_route || method == "POST" || method == "PUT" {
        let ip = peer_ip(stream)?;
        if let Some(retry) = auth_limiter.check_request(ip)? {
            audit_auth_event(ip, None, "request_rate_limit");
            return respond_rate_limited(stream, retry);
        }
    }
    if rest == "login" {
        if method == "POST" {
            return api_login(stream, body, context);
        }
        return respond_json(stream, 405, "{\"error\":\"method not allowed\"}");
    }
    if rest == "logout" {
        if method == "POST" {
            return api_logout(stream, headers, context);
        }
        return respond_json(stream, 405, "{\"error\":\"method not allowed\"}");
    }
    if rest == "me" {
        if method == "GET" {
            return api_me(stream, headers, context);
        }
        return respond_json(stream, 405, "{\"error\":\"method not allowed\"}");
    }
    if rest == "meta" && method == "GET" {
        return api_meta(stream);
    }

    let accounts_enabled = match accounts.accounts_enabled() {
        Ok(enabled) => enabled,
        Err(_) => {
            return respond_json(stream, 500, "{\"error\":\"authentication unavailable\"}");
        }
    };

    // #174: token management uses bearer auth before accounts and
    // session-or-bearer auth afterwards (the list is masked; only POST returns
    // a secret, exactly once).
    if token_route {
        let actor_id = if accounts_enabled {
            require_session_or_bearer(stream, repo, headers, context, method != "GET")?
        } else {
            require_bearer_actor(stream, repo, headers, auth_limiter)?
        };
        let Some(actor_id) = actor_id else {
            return Ok(());
        };
        return api_tokens_route(stream, method, rest, repo, body, &actor_id);
    }
    // Write endpoints (agent API, #80): POST only, token-protected.
    // A GET on a write route is refused with 405 (write path is POST-only).
    if method == "POST" {
        let Some(actor_id) = require_write_actor(stream, repo, headers, context, accounts_enabled)?
        else {
            return Ok(());
        };
        return api_write_route(stream, rest, repo, body, &actor_id);
    }
    // #137: PUT is the config-update verb (whitelisted keys only).
    if method == "PUT" {
        let Some(actor_id) = require_write_actor(stream, repo, headers, context, accounts_enabled)?
        else {
            return Ok(());
        };
        return api_put_route(stream, rest, repo, body, &actor_id);
    }
    if !require_read_access(stream, repo, headers, context, accounts_enabled)? {
        return Ok(());
    }

    // Reads: GET only, loopback-only, tokenless until the first account exists.
    // A GET on a write-only subroute (records/propose) tells the caller to POST.
    if let Some(t) = rest.strip_prefix("issues/") {
        // records/proposals are GET-readable (#98 timeline/queue); only the
        // POST-only writes (records append, propose, approve, reject) are
        // refused with guidance on GET.
        if matches!(
            t.rsplit_once('/'),
            Some((_, "propose" | "approve" | "reject"))
        ) {
            return respond_json(
                stream,
                405,
                "{\"error\":\"write endpoint: POST with Authorization: Bearer <token>\"}",
            );
        }
    }
    if method != "GET" {
        return respond_json(stream, 405, "{\"error\":\"read-only viewer: GET only\"}");
    }
    if rest == "issues" {
        // #212: GET /api/issues?q=<query> — same matcher as the CLI.
        return api_issues(stream, repo, scope.project_prefix, scope.search.as_deref());
    }
    if let Some(tail) = rest.strip_prefix("issues/") {
        if let Some((id, verb)) = tail.split_once('/') {
            match verb {
                "proposals" => return api_issue_proposals(stream, repo, id),
                "records" => return api_issue_records(stream, repo, id),
                // #252: human-side history (tokenless read like the others).
                "history" => return api_issue_history(stream, repo, id),
                _ => {}
            }
        }
    }
    if let Some(id) = rest.strip_prefix("issues/") {
        if id.contains('/') {
            return respond_json(stream, 404, "{\"error\":\"unknown api route\"}");
        }
        return api_issue_detail(stream, repo, id);
    }
    if rest == "projects" {
        return api_projects(stream, repo);
    }
    // #137: whitelisted, secret-free config view (api_token never returned).
    if rest == "config" {
        return api_config_get(stream, repo);
    }
    if rest == "releases" {
        return api_releases(stream, repo);
    }
    if let Some(id) = rest.strip_prefix("releases/") {
        return api_release_detail(stream, repo, id);
    }
    respond_json(stream, 404, "{\"error\":\"unknown api route\"}")
}

/// GET /api/meta (#143): public product metadata, including on the login screen.
/// Shape: {"product":"tissue","version":"…","api_version":"v1",
/// "license":"GPL-3.0-only","license_url":"…","build":{"target":"…","profile":"release"}}.
/// Absolute filesystem paths are never returned (#283).
fn api_meta(stream: &mut TcpStream) -> Result<(), String> {
    let body = format!(
        "{{\"product\":\"tissue\",\"version\":{},\"api_version\":{},\"license\":{},\"license_url\":{},\"build\":{{\"target\":{},\"profile\":\"release\"}}}}",
        json_str(tissue_core::VERSION),
        json_str(tissue_core::API_VERSION),
        json_str(tissue_core::LICENSE),
        json_str("https://github.com/huukit/tissue/blob/main/LICENSE"),
        json_str(tissue_core::BUILD_TARGET),
    );
    respond_json(stream, 200, &body)
}

/// GET /api/projects — the configured project mapping under the shared
/// read-auth rules. Shape: {"default": "...", "projects": [...]}.
fn api_projects(stream: &mut TcpStream, repo: &Path) -> Result<(), String> {
    let grepo = tissue_core::git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let projects = tissue_core::projects::Projects::new(grepo);
    let list = projects.list()?;
    let default = projects.default_name()?;
    let items: Vec<String> = list
        .iter()
        .map(|(name, prefix)| {
            format!(
                "{{\"name\":{},\"prefix\":{},\"default\":{}}}",
                json_str(name),
                json_str(prefix),
                if *name == default { "true" } else { "false" }
            )
        })
        .collect();
    respond_json(
        stream,
        200,
        &format!(
            "{{\"default\":{},\"projects\":[{}]}}",
            json_str(&default),
            items.join(",")
        ),
    )
}

/// GET /api/config (#137): the whitelisted view of `.tissue/config.yml` under
/// the shared read-auth rules. `api_token` is never included.
fn api_config_get(stream: &mut TcpStream, repo: &Path) -> Result<(), String> {
    match tissue_core::config::whitelisted_view(repo) {
        Ok(view) => {
            let body = serde_json::to_string(&view).unwrap_or_else(|_| "{}".into());
            respond_json(stream, 200, &body)
        }
        Err(e) => respond_error(stream, 400, &e),
    }
}

/// PUT /api/config (#137): update whitelisted top-level keys of
/// `.tissue/config.yml` — token-protected, one commit per change.
/// `api_token` and any non-whitelisted key are rejected (400) before
/// anything is written.
fn api_put_route(
    stream: &mut TcpStream,
    rest: &str,
    repo: &Path,
    body: &[u8],
    actor_id: &str,
) -> Result<(), String> {
    if rest != "config" {
        return respond_json(stream, 404, "{\"error\":\"unknown api route\"}");
    }
    let payload = match std::str::from_utf8(body) {
        Ok(s) => s,
        Err(_) => {
            return respond_json(
                stream,
                400,
                "{\"error\":\"request body must be UTF-8 JSON\"}",
            )
        }
    };
    let v = match parse_json_body(payload) {
        Ok(v) => v,
        Err(_) => {
            return respond_json(
                stream,
                400,
                "{\"error\":\"request body must be a JSON object of top-level config keys\"}",
            )
        }
    };
    let Some(obj) = v.as_object() else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"request body must be a JSON object of top-level config keys\"}",
        );
    };
    let mut updates = std::collections::BTreeMap::new();
    for (k, val) in obj {
        if k == "actor" {
            continue; // metadata, not a config key
        }
        updates.insert(k.clone(), val.clone());
    }
    // #192: commit actor is the token-derived actor, not a body field.
    let grepo = tissue_core::git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let author = tissue_core::git::Author {
        name: actor_id.to_string(),
        email: format!("{actor_id}@tissue.local"),
    };
    match tissue_core::config::apply_whitelisted_update(&grepo, &updates, &author) {
        Ok(()) => respond_json(stream, 200, "{\"updated\":true}"),
        Err(e) => respond_error(stream, 400, &e),
    }
}

/// POST /api/projects {"name": "...", "prefix": "...", "actor"?} —
/// create a project through the same core module as the CLI (#135):
/// one validation, one commit path, no drift.
fn api_write_create_project(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    payload: &str,
) -> Result<(), String> {
    let v = match parse_json_body(payload) {
        Ok(v) => v,
        Err(code) => return respond_json(
            stream,
            code,
            "{\"error\":\"request body must be a JSON object: {\"name\",\"prefix\",(\"actor\")}\"}",
        ),
    };
    let (Some(name), Some(prefix)) = (json_field(&v, "name"), json_field(&v, "prefix")) else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have string fields: name, prefix\"}",
        );
    };
    let grepo = tissue_core::git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let author = tissue_core::git::Author {
        name: actor_id.to_string(),
        email: format!("{actor_id}@tissue.local"),
    };
    match tissue_core::projects::Projects::new(grepo).add(name, prefix, &author) {
        // #175: return the created project so the GUI can select it without
        // a re-read race.
        Ok(()) => respond_json(
            stream,
            201,
            &format!(
                "{{\"created\":true,\"project\":{{\"name\":{},\"prefix\":{},\"default\":false}}}}",
                json_str(name),
                json_str(prefix)
            ),
        ),
        // Conflicts (duplicate prefix, name remap, invalid input) are 409s
        // for existing state, 400s for bad input — both clean JSON.
        Err(
            e @ (tissue_core::projects::ProjectError::DuplicatePrefix { .. }
            | tissue_core::projects::ProjectError::NameMapsToOtherPrefix { .. }),
        ) => respond_json(
            stream,
            409,
            &format!("{{\"error\":{}}}", json_str(&api_error(&e.to_string()))),
        ),
        Err(e) => respond_json(
            stream,
            400,
            &format!("{{\"error\":{}}}", json_str(&api_error(&e.to_string()))),
        ),
    }
}

/// POST /api/releases {"id": "v1.2.3", "title": "...", ("body", "actor")?} —
/// create a release through the same core path as `tissue release create`
/// (#81/#173): one validation, one commit, no CLI/API drift.
fn api_write_create_release(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    payload: &str,
) -> Result<(), String> {
    let v = match parse_json_body(payload) {
        Ok(v) => v,
        Err(code) => return respond_json(
            stream,
            code,
            "{\"error\":\"request body must be a JSON object: {\"id\",\"title\",(\"body\",\"actor\")}\"}",
        ),
    };
    let (Some(id), Some(title)) = (json_field(&v, "id"), json_field(&v, "title")) else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have string fields: id, title\"}",
        );
    };
    let body = json_field(&v, "body").unwrap_or("");
    let grepo = tissue_core::git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let author = tissue_core::git::Author {
        name: actor_id.to_string(),
        email: format!("{actor_id}@tissue.local"),
    };
    match tissue_core::releases::Releases::new(grepo).create(
        id,
        title,
        body,
        &crate::now_utc(),
        &author,
    ) {
        Ok(()) => respond_json(
            stream,
            201,
            &format!(
                "{{\"created\":{},\"title\":{}}}",
                json_str(id),
                json_str(title)
            ),
        ),
        // Duplicate release is a state conflict; bad id/title is bad input.
        Err(tissue_core::releases::Error::Conflict(m)) => respond_error(stream, 409, &m),
        Err(e) => respond_json(
            stream,
            400,
            &format!("{{\"error\":{}}}", json_str(&api_error(&e.to_string()))),
        ),
    }
}

// ---------------------------------------------------------------------------
// Agent write API (#80): append/propose only, never the human format directly
// (STATE.md decision 4). All writes go through tissue-core so the
// commit-per-mutation audit trail and stream invariants hold.
// ---------------------------------------------------------------------------

/// The repo's API token inputs for write auth (#159): the
/// TISSUE_API_TOKEN env override first (untracked, deployment-friendly),
/// then the managed hash-only `tokens:` entries plus a legacy plaintext
/// `api_token:` line in config.yml (kept working; `tissue token list`
/// reports it as a migration item). Absent/empty everywhere means the
/// write API is disabled.
fn env_token_override() -> Option<String> {
    std::env::var("TISSUE_API_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

fn token_store(repo: &Path) -> Option<tissue_core::tokens::TokenStore> {
    tissue_core::git::Repo::open(repo)
        .ok()
        .map(tissue_core::tokens::TokenStore::new)
}

/// Resolve a presented bearer token to a label, or None when it matches no
/// valid token (env override, managed hash entry, or legacy plaintext line).
/// All comparisons are constant-time (tissue-core::tokens).
/// #192: resolve a presented bearer token to its full entry (id + label).
fn resolve_token_entry(repo: &Path, presented: &str) -> Option<tissue_core::tokens::TokenEntry> {
    let env = env_token_override();
    if let Some(store) = token_store(repo) {
        if let Some(entry) = store.resolve(presented, env.as_deref()) {
            return Some(entry);
        }
    }
    // Legacy plaintext line (pre-#159 repos) — operator-held, maps to human.
    if let Some(legacy) = tissue_core::tokens::legacy_plaintext_token(repo) {
        if tissue_core::tokens::constant_time_eq(&legacy, presented) {
            return Some(tissue_core::tokens::TokenEntry {
                id: "legacy".to_string(),
                label: "human:legacy-api-token".to_string(),
                sha256: String::new(),
                created: String::new(),
            });
        }
    }
    None
}

/// #192: the workflow actor id is derived SERVER-SIDE from the resolved
/// token's label — a client-supplied `actor` field never drives workflow
/// routing. Env/legacy tokens are operator-held and map to `human:`.
fn actor_from_token(repo: &Path, presented: &str) -> Option<String> {
    let entry = resolve_token_entry(repo, presented)?;
    let label = entry.label;
    if label.starts_with("agent:") || label.starts_with("human:") {
        Some(label)
    } else {
        Some(format!("human:{}", label.replace(' ', "-")))
    }
}

/// True when any write auth is configured at all (env override, a managed
/// token, or a legacy line) — used for the startup note (#120).
fn write_auth_configured(repo: &Path) -> bool {
    if env_token_override().is_some() {
        return true;
    }
    if let Some(store) = token_store(repo) {
        if !store.list().unwrap_or_default().is_empty() {
            return true;
        }
    }
    tissue_core::tokens::legacy_plaintext_token(repo).is_some()
}

fn bearer_token(headers: &str) -> Option<String> {
    headers.lines().find_map(|h| {
        let (name, value) = h.split_once(':')?;
        if !name.trim().eq_ignore_ascii_case("authorization") {
            return None;
        }
        let v = value.trim();
        let token = v.strip_prefix("Bearer ")?;
        Some(token.trim().to_string())
    })
}

fn peer_ip(stream: &TcpStream) -> Result<IpAddr, String> {
    stream
        .peer_addr()
        .map(|addr| addr.ip())
        .map_err(|e| format!("reading peer address: {e}"))
}

fn audit_auth_event(ip: IpAddr, actor: Option<&str>, event: &str) {
    let actor: String = actor
        .unwrap_or("unknown")
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .take(128)
        .collect();
    eprintln!(
        "auth audit: event={event} ip={ip} actor={actor} utc={}",
        crate::now_utc()
    );
}

fn respond_rate_limited(stream: &mut TcpStream, retry: Duration) -> Result<(), String> {
    let headers = format!(
        "Cache-Control: no-store\r\nRetry-After: {}\r\n",
        retry.as_secs().max(1)
    );
    write_response(
        stream,
        429,
        "application/json",
        b"{\"error\":\"too many requests\"}",
        &headers,
    )
}

/// Shared bearer gate for write-ish routes (#159/#174): 503 when no token
/// is configured at all, 401 on missing/invalid/revoked. The token value is
/// never logged or echoed. Returns Ok(true) when authed; Ok(false) when the
/// error response was already sent (caller must stop).
/// #192: authenticate the bearer token and derive the workflow actor id from
/// the resolved token's label (server-side only). Returns Ok(Some(actor))
/// on success; on failure the error response is already written and Ok(None)
/// is returned.
fn require_bearer_actor(
    stream: &mut TcpStream,
    repo: &Path,
    headers: &str,
    auth_limiter: &AuthLimiter,
) -> Result<Option<String>, String> {
    require_bearer_actor_impl(stream, repo, headers, auth_limiter, true)
}

fn require_bearer_actor_impl(
    stream: &mut TcpStream,
    repo: &Path,
    headers: &str,
    auth_limiter: &AuthLimiter,
    require_configured: bool,
) -> Result<Option<String>, String> {
    if require_configured && !write_auth_configured(repo) {
        respond_json(
            stream,
            503,
            "{\"error\":\"write API disabled: no token configured (tissue token issue, or TISSUE_API_TOKEN env)\"}",
        )?;
        return Ok(None);
    }
    let ip = peer_ip(stream)?;
    let key = AuthKey::Ip(ip);
    if let Some(retry) = auth_limiter.check_failure(&key)? {
        audit_auth_event(ip, None, "bearer_lockout");
        respond_rate_limited(stream, retry)?;
        return Ok(None);
    }
    let error = match bearer_token(headers) {
        Some(provided) => match actor_from_token(repo, &provided) {
            Some(actor) => return Ok(Some(actor)),
            None => "invalid or revoked token",
        },
        None => "missing Authorization: Bearer <token> header",
    };
    let retry = auth_limiter.record_failure(&key)?;
    audit_auth_event(
        ip,
        None,
        if retry.is_some() {
            "bearer_lockout"
        } else {
            "bearer_failure"
        },
    );
    if let Some(retry) = retry {
        respond_rate_limited(stream, retry)?;
    } else {
        respond_json(stream, 401, &format!("{{\"error\":{}}}", json_str(error)))?;
    }
    Ok(None)
}

const SESSION_COOKIE: &str = "tissue_session";

fn header_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim().eq_ignore_ascii_case(name) {
            Some(value.trim())
        } else {
            None
        }
    })
}

fn cookie_value<'a>(headers: &'a str, name: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if !key.trim().eq_ignore_ascii_case("cookie") {
            return None;
        }
        value.split(';').find_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            if key == name {
                Some(value.trim())
            } else {
                None
            }
        })
    })
}

fn session_cookie(raw_id: &str) -> String {
    format!("{SESSION_COOKIE}={raw_id}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=86400")
}

fn clear_session_cookie() -> String {
    format!("{SESSION_COOKIE}=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0")
}

fn require_session_actor(
    stream: &mut TcpStream,
    headers: &str,
    context: &RouteContext<'_>,
    csrf_required: bool,
) -> Result<Option<String>, String> {
    let Some(raw_id) = cookie_value(headers, SESSION_COOKIE) else {
        respond_json(stream, 401, "{\"error\":\"authentication required\"}")?;
        return Ok(None);
    };
    let now = tissue_core::accounts::now_unix();
    let Some(view) = context.sessions.validate_at(raw_id, now)? else {
        respond_json(stream, 401, "{\"error\":\"authentication required\"}")?;
        return Ok(None);
    };
    if !context.accounts.contains(&view.username)? {
        let _ = context.sessions.logout(raw_id, now)?;
        respond_json(stream, 401, "{\"error\":\"authentication required\"}")?;
        return Ok(None);
    }
    if csrf_required {
        let Some(supplied) = header_value(headers, "x-csrf-token") else {
            respond_json(stream, 403, "{\"error\":\"CSRF token required\"}")?;
            return Ok(None);
        };
        if !context
            .sessions
            .verify_csrf_at(&view.id_sha256, supplied, now)?
        {
            respond_json(stream, 403, "{\"error\":\"invalid CSRF token\"}")?;
            return Ok(None);
        }
    }
    Ok(Some(format!("human:{}", view.username)))
}

fn require_session_or_bearer(
    stream: &mut TcpStream,
    repo: &Path,
    headers: &str,
    context: &RouteContext<'_>,
    csrf_required: bool,
) -> Result<Option<String>, String> {
    if bearer_token(headers).is_some() {
        return require_bearer_actor_impl(stream, repo, headers, context.auth_limiter, false);
    }
    require_session_actor(stream, headers, context, csrf_required)
}

fn require_write_actor(
    stream: &mut TcpStream,
    repo: &Path,
    headers: &str,
    context: &RouteContext<'_>,
    accounts_enabled: bool,
) -> Result<Option<String>, String> {
    if accounts_enabled {
        require_session_or_bearer(stream, repo, headers, context, true)
    } else {
        require_bearer_actor(stream, repo, headers, context.auth_limiter)
    }
}

fn require_read_access(
    stream: &mut TcpStream,
    repo: &Path,
    headers: &str,
    context: &RouteContext<'_>,
    accounts_enabled: bool,
) -> Result<bool, String> {
    if !accounts_enabled {
        return Ok(true);
    }
    Ok(require_session_or_bearer(stream, repo, headers, context, false)?.is_some())
}

fn api_login(
    stream: &mut TcpStream,
    body: &[u8],
    context: &RouteContext<'_>,
) -> Result<(), String> {
    let payload = match std::str::from_utf8(body) {
        Ok(payload) => payload,
        Err(_) => {
            return respond_json(stream, 400, "{\"error\":\"body must be UTF-8 JSON\"}");
        }
    };
    let value = match parse_json_body(payload) {
        Ok(value) => value,
        Err(code) => {
            return respond_json(stream, code, "{\"error\":\"body must be a JSON object\"}");
        }
    };
    let (Some(username), Some(password)) = (
        json_field(&value, "username"),
        json_field(&value, "password"),
    ) else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have string fields: username, password\"}",
        );
    };
    let ip = peer_ip(stream)?;
    let actor = format!("human:{username}");
    let key = AuthKey::Login {
        ip,
        username: if username.len() <= 64 {
            username.to_string()
        } else {
            "\0invalid".to_string()
        },
    };
    if let Some(retry) = context.auth_limiter.check_failure(&key)? {
        audit_auth_event(ip, Some(&actor), "login_lockout");
        return respond_rate_limited(stream, retry);
    }
    match context.accounts.verify(username, password) {
        Ok(Some(account)) => {
            context.auth_limiter.reset(&key)?;
            let secrets = match context
                .sessions
                .create_at(&account.username, tissue_core::accounts::now_unix())
            {
                Ok(secrets) => secrets,
                Err(_) => {
                    audit_auth_event(ip, Some(&actor), "login_error");
                    return respond_json(stream, 503, "{\"error\":\"could not create session\"}");
                }
            };
            audit_auth_event(ip, Some(&actor), "login_ok");
            let body = format!(
                "{{\"authenticated\":true,\"username\":{},\"csrf_token\":{}}}",
                json_str(&account.username),
                json_str(&secrets.csrf_token)
            );
            let headers = format!(
                "Cache-Control: no-store\r\nSet-Cookie: {}\r\n",
                session_cookie(&secrets.id)
            );
            write_response(stream, 200, "application/json", body.as_bytes(), &headers)
        }
        Ok(None) => {
            let retry = context.auth_limiter.record_failure(&key)?;
            audit_auth_event(
                ip,
                Some(&actor),
                if retry.is_some() {
                    "login_lockout"
                } else {
                    "login_failure"
                },
            );
            if let Some(retry) = retry {
                respond_rate_limited(stream, retry)
            } else {
                respond_json(stream, 401, "{\"error\":\"invalid username or password\"}")
            }
        }
        Err(_) => {
            audit_auth_event(ip, Some(&actor), "login_error");
            respond_json(stream, 500, "{\"error\":\"authentication unavailable\"}")
        }
    }
}

fn api_logout(
    stream: &mut TcpStream,
    headers: &str,
    context: &RouteContext<'_>,
) -> Result<(), String> {
    let Some(actor) = require_session_actor(stream, headers, context, true)? else {
        return Ok(());
    };
    if let Some(raw_id) = cookie_value(headers, SESSION_COOKIE) {
        let _ = context
            .sessions
            .logout(raw_id, tissue_core::accounts::now_unix())?;
    }
    audit_auth_event(peer_ip(stream)?, Some(&actor), "logout");
    let response_headers = format!(
        "Cache-Control: no-store\r\nSet-Cookie: {}\r\n",
        clear_session_cookie()
    );
    write_response(
        stream,
        200,
        "application/json",
        b"{\"authenticated\":false}",
        &response_headers,
    )
}

fn api_me(stream: &mut TcpStream, headers: &str, context: &RouteContext<'_>) -> Result<(), String> {
    let enabled = match context.accounts.accounts_enabled() {
        Ok(enabled) => enabled,
        Err(_) => {
            return respond_json(stream, 500, "{\"error\":\"authentication unavailable\"}");
        }
    };
    if !enabled {
        return respond_json(
            stream,
            200,
            "{\"authenticated\":false,\"accounts_enabled\":false}",
        );
    }
    let Some(raw_id) = cookie_value(headers, SESSION_COOKIE) else {
        return respond_json(
            stream,
            200,
            "{\"authenticated\":false,\"accounts_enabled\":true}",
        );
    };
    let now = tissue_core::accounts::now_unix();
    let Some(me) = context.sessions.issue_csrf_at(raw_id, now)? else {
        return respond_json(
            stream,
            200,
            "{\"authenticated\":false,\"accounts_enabled\":true}",
        );
    };
    if !context.accounts.contains(&me.username)? {
        let _ = context.sessions.logout(raw_id, now)?;
        return respond_json(
            stream,
            200,
            "{\"authenticated\":false,\"accounts_enabled\":true}",
        );
    }
    respond_json(
        stream,
        200,
        &format!(
            "{{\"authenticated\":true,\"accounts_enabled\":true,\"username\":{},\"csrf_token\":{}}}",
            json_str(&me.username),
            json_str(&me.csrf_token)
        ),
    )
}

/// #174: token management for the Settings page. Every verb requires
/// bearer auth before accounts and session-or-bearer auth afterwards.
/// `GET /api/tokens` lists id/label/created (masked — never
/// hashes, never secrets) plus a `legacy` flag when a plaintext `api_token:`
/// line still exists; `POST /api/tokens {"label"}` issues one and returns
/// the secret exactly once; `POST /api/tokens/<id>/revoke` fails closed.
/// Each mutation is one commit via TokenStore (hash-only storage).
fn api_tokens_route(
    stream: &mut TcpStream,
    method: &str,
    rest: &str,
    repo: &Path,
    body: &[u8],
    actor_id: &str,
) -> Result<(), String> {
    let rest = rest.trim_matches('/');
    let Some(store) = token_store(repo) else {
        return respond_json(stream, 500, "{\"error\":\"opening git repo\"}");
    };
    if rest == "tokens" {
        return match method {
            "GET" => {
                let entries = store.list()?;
                let items: Vec<String> = entries
                    .iter()
                    .map(|t| {
                        format!(
                            "{{\"id\":{},\"label\":{},\"created\":{}}}",
                            json_str(&t.id),
                            json_str(&t.label),
                            json_str(&t.created)
                        )
                    })
                    .collect();
                let legacy = store.has_legacy_plaintext_token();
                respond_json(
                    stream,
                    200,
                    &format!("{{\"tokens\":[{}],\"legacy\":{}}}", items.join(","), legacy),
                )
            }
            "POST" => {
                let payload = match std::str::from_utf8(body) {
                    Ok(s) => s,
                    Err(_) => {
                        return respond_json(stream, 400, "{\"error\":\"body must be UTF-8 JSON\"}")
                    }
                };
                let v = match parse_json_body(payload) {
                    Ok(v) => v,
                    Err(code) => {
                        return respond_json(
                            stream,
                            code,
                            "{\"error\":\"body must be a JSON object: {\\\"label\\\"}\"}",
                        )
                    }
                };
                let Some(label) = json_field(&v, "label") else {
                    return respond_json(
                        stream,
                        400,
                        "{\"error\":\"body must have a string field: label\"}",
                    );
                };
                let author = tissue_core::git::Author {
                    name: actor_id.to_string(),
                    email: format!("{actor_id}@tissue.local"),
                };
                match store.issue(label, &author, &crate::now_utc()) {
                    Ok((secret, id)) => respond_json(
                        stream,
                        201,
                        &format!(
                            "{{\"id\":{},\"label\":{},\"secret\":{}}}",
                            json_str(&id),
                            json_str(label),
                            json_str(&secret)
                        ),
                    ),
                    Err(tissue_core::tokens::TokenError::DuplicateLabel(m)) => {
                        respond_error(stream, 409, &m)
                    }
                    Err(e) => respond_json(
                        stream,
                        400,
                        &format!("{{\"error\":{}}}", json_str(&api_error(&e.to_string()))),
                    ),
                }
            }
            _ => respond_json(stream, 405, "{\"error\":\"method not allowed\"}"),
        };
    }
    if let Some(tail) = rest.strip_prefix("tokens/") {
        if method == "POST" && tail.ends_with("/revoke") {
            let id = tail.strip_suffix("/revoke").unwrap_or(tail);
            let payload = match std::str::from_utf8(body) {
                Ok(s) => s,
                Err(_) => {
                    return respond_json(stream, 400, "{\"error\":\"body must be UTF-8 JSON\"}")
                }
            };
            let _ = parse_json_body(payload).unwrap_or(serde_json::Value::Null);
            let author = tissue_core::git::Author {
                name: actor_id.to_string(),
                email: format!("{actor_id}@tissue.local"),
            };
            return match store.revoke(id, &author) {
                Ok(entry) => respond_json(
                    stream,
                    200,
                    &format!(
                        "{{\"revoked\":{},\"label\":{}}}",
                        json_str(&entry.id),
                        json_str(&entry.label)
                    ),
                ),
                Err(tissue_core::tokens::TokenError::UnknownId(m)) => {
                    respond_error(stream, 404, &m)
                }
                Err(e) => respond_json(
                    stream,
                    400,
                    &format!("{{\"error\":{}}}", json_str(&api_error(&e.to_string()))),
                ),
            };
        }
        return respond_json(stream, 404, "{\"error\":\"unknown api route\"}");
    }
    respond_json(stream, 404, "{\"error\":\"unknown api route\"}")
}

fn api_write_route(
    stream: &mut TcpStream,
    rest: &str,
    repo: &Path,
    body: &[u8],
    actor_id: &str,
) -> Result<(), String> {
    let payload = match std::str::from_utf8(body) {
        Ok(s) => s,
        Err(_) => {
            return respond_json(
                stream,
                400,
                "{\"error\":\"request body must be UTF-8 JSON\"}",
            )
        }
    };
    let rest = rest.trim_matches('/');
    // #189: probe the configured agent (no issue touched).
    if rest == "agent/test" {
        return api_write_agent_test(stream, repo);
    }
    if rest == "issues" {
        return api_write_create_issue(stream, repo, actor_id, payload);
    }
    if rest == "projects" {
        return api_write_create_project(stream, repo, actor_id, payload);
    }
    if rest == "releases" {
        return api_write_create_release(stream, repo, actor_id, payload);
    }
    if let Some(tail) = rest.strip_prefix("issues/") {
        let Some((id, verb)) = tail.split_once('/') else {
            return respond_json(stream, 404, "{\"error\":\"unknown api route\"}");
        };
        match verb {
            "records" => return api_write_append_record(stream, repo, actor_id, id, payload),
            "propose" => return api_write_propose(stream, repo, actor_id, id, payload),
            "approve" => {
                return api_write_decide(stream, repo, actor_id, id, payload, Decision::Approve)
            }
            "reject" => {
                return api_write_decide(stream, repo, actor_id, id, payload, Decision::Reject)
            }
            "sync" => return api_write_sync(stream, repo, actor_id, id, payload),
            "edit" => return api_write_edit(stream, repo, actor_id, id, payload),
            _ => {
                return respond_json(stream, 404, "{\"error\":\"unknown api route\"}");
            }
        }
    }
    respond_json(stream, 404, "{\"error\":\"unknown api route\"}")
}

fn json_field<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

fn parse_json_body(payload: &str) -> Result<serde_json::Value, u16> {
    serde_json::from_str(payload).map_err(|_| 400u16)
}

/// #189: POST /api/agent/test — probe the configured agent without touching
/// any issue. Response: {ok, mode, detail, latency_ms, error?}.
fn api_write_agent_test(stream: &mut TcpStream, repo: &Path) -> Result<(), String> {
    match tissue_core::config::agent_config(repo) {
        Ok(None) => respond_json(
            stream,
            400,
            "{\"ok\":false,\"error\":\"no agent: block configured in .tissue/config.yml\"}",
        ),
        Ok(Some(agent)) => {
            let mode = match agent.mode {
                tissue_core::config::AgentMode::Command => "command",
                tissue_core::config::AgentMode::Http => "http",
            };
            let out = tissue_core::config::test_agent(repo, &agent);
            let ok = out.exit_code == Some(0) || out.http_status == Some(200);
            let detail = if out.timed_out {
                format!("timed out after {}s", agent.timeout_sec)
            } else if let Some(code) = out.exit_code {
                format!("exit code {code}")
            } else if let Some(http) = out.http_status {
                format!("HTTP {http}")
            } else {
                "no response".to_string()
            };
            let body = format!(
                "{{\"ok\":{},\"mode\":{},\"detail\":{},\"latency_ms\":{},\"error\":{}}}",
                if ok { "true" } else { "false" },
                json_str(mode),
                json_str(&detail),
                out.duration_ms,
                json_str(&out.stderr_tail),
            );
            respond_json(stream, if ok { 200 } else { 502 }, &body)
        }
        // #196 cross-PR finding: config-parse errors embed the absolute
        // config path — sanitize via api_error (defined with #207's PR;
        // inline the same redaction here so this branch is safe standalone).
        Err(e) => {
            let sanitized = e.replace(
                &repo.join(".tissue/config.yml").display().to_string(),
                "<config.yml>",
            );
            eprintln!("api error (400): {e}");
            respond_json(
                stream,
                400,
                &format!("{{\"error\":{}}}", json_str(&sanitized)),
            )
        }
    }
}

/// POST /api/issues  {"id": "IAM-9", "title": "...", "actor": "agent:dev-1",
///                    (optional) "body", "project", "type", "parent", "summary"}
/// Creates an issue (human format untouched by the agent afterwards).
fn api_write_create_issue(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    payload: &str,
) -> Result<(), String> {
    let v =
        match parse_json_body(payload) {
            Ok(v) => v,
            Err(code) => return respond_json(
                stream,
                code,
                "{\"error\":\"request body must be a JSON object: {\"id\",\"title\",\"actor\"}\"}",
            ),
        };
    let (Some(id), Some(title)) = (json_field(&v, "id"), json_field(&v, "title")) else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have string fields: id, title, (optional) actor\"}",
        );
    };
    // #134: optional body (the GUI prefills the CLI's Summary/AC template).
    let body = json_field(&v, "body");
    // #172: optional project — same shared validation as the CLI.
    let project = json_field(&v, "project");
    // #211: optional type (feature|task|bug, default task) + parent id.
    let issue_type = json_field(&v, "type");
    let parent = json_field(&v, "parent");
    // #250: optional summary paragraph.
    let summary = json_field(&v, "summary");
    match crate::api_write::create_issue(
        repo,
        &crate::api_write::CreateIssue {
            id,
            title,
            body,
            actor_id,
            project,
            issue_type,
            parent,
            summary,
        },
    ) {
        Ok(()) => respond_json(
            stream,
            201,
            &format!(
                "{{\"created\":{},\"title\":{},\"flow\":{}}}",
                json_str(id),
                json_str(title),
                if actor_id.starts_with("agent:") {
                    json_str("proposed-needs-review")
                } else {
                    json_str("direct")
                }
            ),
        ),
        Err(e) => respond_error(stream, 400, &e),
    }
}

/// POST /api/issues/<id>/records  {"type": "observation", "data": {...}, "actor": "agent:dev-1"}
/// Appends an agent-writable record to the issue's stream.
fn api_write_append_record(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    id: &str,
    payload: &str,
) -> Result<(), String> {
    let v =
        match parse_json_body(payload) {
            Ok(v) => v,
            Err(code) => return respond_json(
                stream,
                code,
                "{\"error\":\"request body must be a JSON object: {\"type\",\"data\",\"actor\"}\"}",
            ),
        };
    let Some(data) = v.get("data") else {
        return respond_json(stream, 400, "{\"error\":\"body must have a data object\"}");
    };
    match crate::api_write::append_record(repo, id, actor_id, data) {
        Ok(seq) => respond_json(stream, 201, &format!("{{\"appended\":true,\"seq\":{seq}}}")),
        Err(e) => respond_error(stream, 400, &e),
    }
}

/// GET /api/issues/<id>/proposals: pending proposals with review context.
/// Read-only; serves the GUI awaiting-decision queue (#98, displayed label per #210).
fn api_issue_proposals(stream: &mut TcpStream, repo: &Path, id: &str) -> Result<(), String> {
    match crate::api_write::pending_proposals(repo, id) {
        Ok(proposals) => {
            let body = serde_json::to_string(&proposals).unwrap_or_else(|_| "[]".into());
            respond_json(stream, 200, &body)
        }
        Err(e) => respond_json(stream, 404, &format!("{{\"error\":{}}}", json_str(&e))),
    }
}

/// GET /api/issues/<id>/history (#252): the issue's git commit log for
/// `.tissue/issues/<id>/`, newest first, tokenless read. Always valid JSON —
/// drafts (no issue.md yet) get their proposal commit(s) from the same dir
/// log, or [] (#249 lesson: never emit truncated JSON).
fn api_issue_history(stream: &mut TcpStream, repo: &Path, id: &str) -> Result<(), String> {
    // Charset-guard the id: it becomes a git path argument below.
    if !tissue_core::human::valid_issue_id(id) {
        return respond_json(
            stream,
            400,
            &format!("{{\"error\":\"invalid issue id: {}\"}}", json_str(id)),
        );
    }
    let dir = issues_dir(repo).join(id);
    if !dir.is_dir() {
        return respond_json(
            stream,
            404,
            &format!("{{\"error\":\"issue not found: {}\"}}", json_str(id)),
        );
    }
    let rel = format!(".tissue/issues/{id}");
    let entries = git::Repo::open(repo)
        .ok()
        .and_then(|g| g.log_path(&rel).ok())
        .unwrap_or_default();
    let body = serde_json::to_string(&entries).unwrap_or_else(|_| "[]".into());
    respond_json(stream, 200, &body)
}

/// GET /api/issues/<id>/records: the agent stream for the timeline view.
/// Read-only (#98).
fn api_issue_records(stream: &mut TcpStream, repo: &Path, id: &str) -> Result<(), String> {
    match crate::api_write::records(repo, id) {
        Ok(records) => {
            let body = serde_json::to_string(&records).unwrap_or_else(|_| "[]".into());
            respond_json(stream, 200, &body)
        }
        Err(e) => respond_json(stream, 404, &format!("{{\"error\":{}}}", json_str(&e))),
    }
}

/// POST /api/issues/<id>/approve and /reject: decide a proposal through
/// the core loop — one commit, stream records identical to the CLI path.
/// Token-protected like every write endpoint (#98).
fn api_write_decide(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    id: &str,
    payload: &str,
    decision: Decision,
) -> Result<(), String> {
    let v = match parse_json_body(payload) {
        Ok(v) => v,
        Err(code) => {
            return respond_json(
                stream,
                code,
                "{\"error\":\"request body must be a JSON object: {\"proposal_id\",\"actor\",(reject)\"reason\"}\"}",
            )
        }
    };
    let Some(proposal_id) = json_field(&v, "proposal_id") else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have string fields: proposal_id, (reject) reason, actor\"}",
        );
    };
    let reason = json_field(&v, "reason");
    if decision == Decision::Reject && reason.is_none() {
        return respond_json(
            stream,
            400,
            "{\"error\":\"rejections are data: a reason is required\"}",
        );
    }
    match crate::api_write::decide(repo, id, proposal_id, decision, reason, actor_id) {
        Ok(commit) => respond_json(
            stream,
            201,
            &format!(
                "{{\"decision\":{},\"proposal_id\":{},\"commit\":{}}}",
                json_str(if decision == Decision::Approve {
                    "approved"
                } else {
                    "rejected"
                }),
                json_str(proposal_id),
                json_str(&commit)
            ),
        ),
        // #192: an actor-kind refusal from core is a 403, not a 400.
        Err(e) if e.contains("may not approve/reject") => respond_error(stream, 403, &e),
        // #196: sanitized body (no fs paths), full detail to stderr.
        Err(e) => respond_error(stream, 400, &e),
    }
}

/// POST /api/issues/<id>/propose
/// {"field":"title","current":"...","proposed":"...","rationale":"...","actor":"agent:dev-1"}
/// Creates a proposal via the core loop: tags needs-review, one commit;
/// the human format is never written directly.
fn api_write_propose(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    id: &str,
    payload: &str,
) -> Result<(), String> {
    let v = match parse_json_body(payload) {
        Ok(v) => v,
        Err(code) => {
            return respond_json(
                stream,
                code,
                "{\"error\":\"request body must be a JSON object: {\"field\",\"current\",\"proposed\",\"rationale\",\"actor\"}\"}",
            )
        }
    };
    let (Some(field), Some(current), Some(proposed)) = (
        json_field(&v, "field"),
        json_field(&v, "current"),
        json_field(&v, "proposed"),
    ) else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have string fields: field, current, proposed, (optional) rationale, actor\"}",
        );
    };
    let rationale = json_field(&v, "rationale").unwrap_or("");
    match crate::api_write::propose(repo, id, field, current, proposed, rationale, actor_id) {
        Ok(proposal_id) => respond_json(
            stream,
            201,
            &format!(
                "{{\"proposal_id\":{},\"state\":\"proposed\",\"tagged\":\"needs-review\"}}",
                json_str(&proposal_id)
            ),
        ),
        Err(e) => respond_error(stream, 400, &e),
    }
}

/// POST /api/issues/<id>/sync {"summary": "...", "actor": "human:..."}
/// The sync button (#99 AC3): same core path as the CLI — one human-sync
/// record + one commit with the same message shape.
fn api_write_sync(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    id: &str,
    payload: &str,
) -> Result<(), String> {
    let v = match parse_json_body(payload) {
        Ok(v) => v,
        Err(code) => {
            return respond_json(
                stream,
                code,
                "{\"error\":\"request body must be a JSON object: {\"summary\",(\"actor\")}\"}",
            )
        }
    };
    let Some(summary) = json_field(&v, "summary") else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have a string field: summary (what changed and why)\"}",
        );
    };
    match crate::api_write::sync(repo, id, summary, actor_id) {
        Ok(agent_outcome) => {
            // #137: surface the agent run outcome (if configured) so the
            // GUI can show success / failure / timeout on the Sync button.
            let agent_json = match &agent_outcome {
                None => "null".to_string(),
                Some(o) => format!(
                    "{{\"exit_code\":{},\"timed_out\":{},\"duration_ms\":{},\"success\":{}}}",
                    match o.exit_code {
                        Some(c) => c.to_string(),
                        None => "null".to_string(),
                    },
                    o.timed_out,
                    o.duration_ms,
                    o.success()
                ),
            };
            respond_json(
                stream,
                201,
                &format!("{{\"synced\":true,\"agent_run\":{agent_json}}}"),
            )
        }
        Err(e) if e.contains("nothing to sync") => {
            // #136: not an error — the human format simply has no changes
            // since the last sync baseline. No record, no commit.
            respond_json(
                stream,
                200,
                &format!("{{\"synced\":false,\"reason\":{}}}", json_str(&e)),
            )
        }
        Err(e) => respond_json(
            stream,
            400,
            &format!("\"error\":{}}}", json_str(&e)).replace("\"error\"", "{\"error\""),
        ),
    }
}

/// POST /api/issues/<id>/edit: human front-matter edit with the #78
/// revision guard. {"expected_revision": N, optional "title"/"summary"/
/// "status"/"release"/"type"/"parent", "actor": "human:..."}. Conflict => 409 with
/// the re-read-and-re-apply message; never a silent overwrite (#99 AC2).
fn api_write_edit(
    stream: &mut TcpStream,
    repo: &Path,
    actor_id: &str,
    id: &str,
    payload: &str,
) -> Result<(), String> {
    let v = match parse_json_body(payload) {
        Ok(v) => v,
        Err(code) => {
            return respond_json(
                stream,
                code,
                "{\"error\":\"request body must be a JSON object: {\"expected_revision\", optional \"title\"/\"status\"/\"release\", (\"actor\")}\"}",
            )
        }
    };
    let Some(rev) = v
        .get("expected_revision")
        .and_then(serde_json::Value::as_u64)
    else {
        return respond_json(
            stream,
            400,
            "{\"error\":\"body must have a numeric expected_revision (the revision you read)\"}",
        );
    };
    let title = json_field(&v, "title");
    // #250: optional summary paragraph (empty string clears).
    let summary = json_field(&v, "summary");
    let status = json_field(&v, "status");
    let release = json_field(&v, "release");
    // #211: optional type + parent flow through the same guarded edit.
    let issue_type = json_field(&v, "type");
    let parent = json_field(&v, "parent");
    if title.is_none()
        && summary.is_none()
        && status.is_none()
        && release.is_none()
        && issue_type.is_none()
        && parent.is_none()
    {
        return respond_json(
            stream,
            400,
            "{\"error\":\"nothing to edit: provide at least one of title, summary, status, release, type, parent\"}",
        );
    }
    if let Some(s) = status {
        // #211: the five workflow states; `closed` stays accepted as an
        // alias for `done` (read-time migration).
        if !matches!(
            s,
            "open" | "in-progress" | "review" | "done" | "rejected" | "closed"
        ) {
            return respond_json(
                stream,
                400,
                "{\"error\":\"status must be one of: open, in-progress, review, done, rejected (closed accepted as done)\"}",
            );
        }
    }
    match crate::api_write::edit_issue(
        repo,
        &crate::api_write::EditIssue {
            id,
            expected_revision: rev,
            title,
            summary,
            status,
            release,
            issue_type,
            parent,
            actor_id,
        },
    ) {
        Ok(()) => respond_json(stream, 200, "{\"edited\":true}"),
        Err(e) => {
            let conflict = e.starts_with("CONFLICT:");
            let code = if conflict { 409 } else { 400 };
            respond_json(
                stream,
                code,
                &format!("\"error\":{}}}", json_str(&e)).replace("\"error\"", "{\"error\""),
            )
        }
    }
}

fn scan_issues(repo: &Path, project_prefix: Option<&str>) -> Vec<IssueFile> {
    let mut issues = Vec::new();
    let Ok(rd) = std::fs::read_dir(issues_dir(repo)) else {
        return issues;
    };
    for entry in rd.filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Ok(issue) = IssueFile::from_path(&path.join("issue.md")) {
            if let Some(p) = project_prefix {
                if !issue.id.starts_with(&format!("{p}-")) {
                    continue;
                }
            }
            issues.push(issue);
            continue;
        }
        // #139: a creation draft (agent-proposed issue, no issue.md yet)
        // surfaces as a needs-review pseudo-issue so the review queue
        // and list can show it.
        if let Some(draft) = creation_draft_summary(repo, &path) {
            if let Some(p) = project_prefix {
                if !draft.id.starts_with(&format!("{p}-")) {
                    continue;
                }
            }
            issues.push(draft);
        }
    }
    issues.sort_by(|a, b| a.id.cmp(&b.id));
    issues
}

/// A creation draft as a reviewable pseudo-issue: needs-review tag, the
/// draft's title, timestamps from the proposal record.
fn creation_draft_summary(repo: &Path, dir: &Path) -> Option<IssueFile> {
    let name = dir.file_name().and_then(|n| n.to_str())?;
    let Ok(grepo) = tissue_core::git::Repo::open(repo) else {
        return None;
    };
    let core = tissue_core::sync::Core::new(grepo);
    let draft = core.creation_draft(name).ok()??;
    let (_pid, title, _body) = draft;
    let mut issue = IssueFile::new(name, &title, IssueStatus::Open, "", "").ok()?;
    issue.add_tag(tissue_core::human::NEEDS_REVIEW, "").ok()?;
    Some(issue)
}

fn issue_summary_json(issue: &IssueFile) -> String {
    format!(
        "{{\"id\":{},\"title\":{},\"summary\":{},\"type\":\"{}\",\"status\":\"{}\",\"parent\":{},\"release\":{},\"tags\":{},\"created\":{},\"updated\":{}}}",
        json_str(&issue.id),
        json_str(&issue.title),
        match &issue.summary {
            Some(s) => json_str(s),
            None => "null".to_string(),
        },
        issue.issue_type.as_str(),
        issue.status.as_str(),
        match &issue.parent {
            Some(p) => json_str(p),
            None => "null".to_string(),
        },
        match &issue.release {
            Some(r) => json_str(r),
            None => "null".to_string(),
        },
        json_list(&issue.tags),
        json_str(&issue.created),
        json_str(&issue.updated),
    )
}

fn api_issues(
    stream: &mut TcpStream,
    repo: &Path,
    project_prefix: Option<&str>,
    search: Option<&str>,
) -> Result<(), String> {
    let issues = scan_issues(repo, project_prefix);
    // #212: filter with the shared core matcher so API and CLI agree.
    let issues: Vec<_> = match search {
        Some(q) if !q.is_empty() => issues
            .into_iter()
            .filter(|i| tissue_core::human::matches_query(i, q))
            .collect(),
        _ => issues,
    };
    let grepo = tissue_core::git::Repo::open(repo).ok();
    let items: Vec<String> = issues
        .iter()
        .map(|i| {
            let mut s = issue_summary_json(i);
            s.pop(); // closing brace
                     // #138: derived last-touch on the summary rows.
            let lt = grepo
                .as_ref()
                .and_then(|g| {
                    tissue_core::sync::Core::new(g.clone())
                        .last_touch(&i.id)
                        .ok()
                })
                .unwrap_or("human");
            s.push_str(&format!(",\"last_touch\":{}}}", json_str(lt)));
            s
        })
        .collect();
    let body = format!("{{\"issues\":[{}]}}", items.join(","));
    respond_json(stream, 200, &body)
}

fn api_issue_detail(stream: &mut TcpStream, repo: &Path, id: &str) -> Result<(), String> {
    let path = issues_dir(repo).join(id).join("issue.md");
    let Ok(issue) = IssueFile::from_path(&path) else {
        // #139: a creation draft has no issue.md yet — serve the draft so
        // the review queue's links work; approval materializes the file.
        if let Some(draft) = creation_draft_summary(repo, &issues_dir(repo).join(id)) {
            let mut summary = issue_summary_json(&draft);
            summary.pop();
            // #249: the summary's closing brace was popped, so the body needs
            // two closing braces — one for the issue object, one for the
            // outer {"issue": ...} envelope.
            let body = "{\"issue\":".to_string() + &summary + ",\"revision\":0,\"body\":\"\"}}";
            return respond_json(stream, 200, &body);
        }
        return respond_json(
            stream,
            404,
            &format!("{{\"error\":\"issue not found: {}\"}}", id),
        );
    };
    // Body inside the issue object (canonical contract, PR #31):
    // {"issue": {<summary fields>, "body": "raw markdown"}}
    let mut summary = issue_summary_json(&issue);
    summary.pop();
    // revision exposed so GUI edits can send expected_revision (#99);
    // last_touch derived from the stream (#138).
    let lt = tissue_core::git::Repo::open(repo)
        .ok()
        .and_then(|g| tissue_core::sync::Core::new(g).last_touch(&issue.id).ok())
        .unwrap_or("human");
    let body = "{\"issue\":".to_string()
        + &summary
        + ",\"revision\":"
        + &issue.revision.to_string()
        + ",\"last_touch\":"
        + &json_str(lt)
        + ",\"body\":"
        + &json_str(&issue.body)
        + "}}";
    respond_json(stream, 200, &body)
}

fn api_releases(stream: &mut TcpStream, repo: &Path) -> Result<(), String> {
    let mut releases = Vec::new();
    if let Ok(rd) = std::fs::read_dir(releases_dir(repo)) {
        for entry in rd.filter_map(|e| e.ok()) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Ok(rel) = ReleaseFile::from_path(&path.join("release.md")) {
                releases.push(format!(
                    "{{\"id\":{},\"title\":{},\"status\":\"{}\",\"created\":{},\"updated\":{}}}",
                    json_str(&rel.id),
                    json_str(&rel.title),
                    rel.status.as_str(),
                    json_str(&rel.created),
                    json_str(&rel.updated),
                ));
            }
        }
    }
    let body = format!("[{}]", releases.join(","));
    respond_json(stream, 200, &body)
}

/// GET /api/releases/{id}: release front matter + assigned issues
/// (derived from issues' front-matter release links, matching the CLI's
/// `release show` derivation via tissue-core::releases). Read-only.
fn api_release_detail(stream: &mut TcpStream, repo: &Path, id: &str) -> Result<(), String> {
    // Path-traversal safety: reject ids that are not a bare v+semver token.
    if !tissue_core::human::valid_release_id(id) {
        return respond_json(
            stream,
            404,
            &format!("{{\"error\":\"release not found: {}\"}}", id),
        );
    }
    let grepo = tissue_core::git::Repo::open(repo).map_err(|e| format!("opening git repo: {e}"))?;
    let releases = tissue_core::releases::Releases::new(grepo);
    let rel = match releases.load(id) {
        Ok(r) => r,
        Err(_) => {
            return respond_json(
                stream,
                404,
                &format!("{{\"error\":\"release not found: {}\"}}", id),
            )
        }
    };
    let assigned = releases
        .assigned_issues(id)
        .map_err(|e| format!("deriving assigned issues: {e}"))
        .unwrap_or_default();
    let issues: Vec<String> = assigned
        .iter()
        .map(|i| {
            format!(
                "{{\"id\":{},\"title\":{},\"status\":\"{}\"}}",
                json_str(&i.id),
                json_str(&i.title),
                i.status.as_str()
            )
        })
        .collect();
    let target = rel
        .target
        .as_deref()
        .map(|t| format!("\"target\":{},", json_str(t)))
        .unwrap_or_default();
    let body = format!(
        "{{\"release\":{{\"id\":{},\"title\":{},\"status\":\"{}\",{target}\"created\":{},\"updated\":{}}},\"issues\":[{}]}}",
        json_str(&rel.id),
        json_str(&rel.title),
        rel.status.as_str(),
        json_str(&rel.created),
        json_str(&rel.updated),
        issues.join(",")
    );
    respond_json(stream, 200, &body)
}

// ---------------------------------------------------------------------------
// Static files (GUI)
// ---------------------------------------------------------------------------

fn static_route(stream: &mut TcpStream, path: &str, gui_root: &Path) -> Result<(), String> {
    let _ = gui_root;
    let rel = path.trim_matches('/');
    let rel = if rel.is_empty() { "index.html" } else { rel };
    // Reject traversal: only simple, separator-free names under the root.
    if rel
        .split('/')
        .any(|seg| seg.is_empty() || seg == ".." || seg.starts_with('.'))
    {
        return respond_static_json(stream, 404, "{\"error\":\"not found\"}");
    }
    let (bytes, ctype) = match rel {
        "index.html" => (gui_index_html().as_bytes(), "text/html; charset=utf-8"),
        "app.js" => (
            GUI_APP_JS.as_bytes(),
            "application/javascript; charset=utf-8",
        ),
        "style.css" => (GUI_STYLE_CSS.as_bytes(), "text/css; charset=utf-8"),
        _ => return respond_static_json(stream, 404, "{\"error\":\"not found\"}"),
    };
    write_response(stream, 200, ctype, bytes, "")
}

const SECURITY_HEADERS: &str = concat!(
    "Content-Security-Policy: default-src 'self'\r\n",
    "X-Frame-Options: DENY\r\n",
    "X-Content-Type-Options: nosniff\r\n"
);

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    ctype: &str,
    body: &[u8],
    extra_headers: &str,
) -> Result<(), String> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\n{SECURITY_HEADERS}{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .and_then(|_| stream.write_all(body))
        .map_err(|e| format!("writing response: {e}"))
}

fn respond_json(stream: &mut TcpStream, status: u16, body: &str) -> Result<(), String> {
    write_response(
        stream,
        status,
        "application/json",
        body.as_bytes(),
        "Cache-Control: no-store\r\n",
    )
}

fn respond_static_json(stream: &mut TcpStream, status: u16, body: &str) -> Result<(), String> {
    write_response(stream, status, "application/json", body.as_bytes(), "")
}

/// #196: sanitize an error string for an API response body — strip absolute
/// filesystem paths (loopback-only, but the tunnel still shouldn't learn
/// the box's layout); the full detail goes to stderr server-side.
fn api_error(e: &str) -> String {
    let mut out = String::with_capacity(e.len());
    let mut rest = e;
    loop {
        match rest.find('/') {
            None => break,
            Some(i) => {
                out.push_str(&rest[..i]);
                // A path token: from the '/' to the next whitespace.
                let end = rest[i..]
                    .find(|c: char| c.is_whitespace())
                    .map(|j| i + j)
                    .unwrap_or(rest.len());
                out.push_str("<path>");
                rest = &rest[end..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// #196: respond with a sanitized error JSON body.
fn respond_error(stream: &mut TcpStream, status: u16, e: &str) -> Result<(), String> {
    eprintln!("api error ({status}): {e}");
    respond_json(
        stream,
        status,
        &format!("{{\"error\":{}}}", json_str(&api_error(e))),
    )
}

/// JSON-encode a string scalar (escaping per RFC 8259 basics).
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_list(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| json_str(s)).collect();
    format!("[{}]", parts.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_timeouts_are_applied_to_accepted_streams() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let timeout = Duration::from_millis(25);
        set_socket_timeouts(&stream, timeout).unwrap();
        let read_timeout = stream.read_timeout().unwrap().expect("read timeout set");
        let write_timeout = stream.write_timeout().unwrap().expect("write timeout set");
        assert!(
            read_timeout >= timeout,
            "read timeout rounded down: {read_timeout:?}"
        );
        assert!(
            write_timeout >= timeout,
            "write timeout rounded down: {write_timeout:?}"
        );
    }

    #[test]
    fn json_str_escapes_control_chars() {
        assert_eq!(json_str("a\"b\\c\nd"), "\"a\\\"b\\\\c\\nd\"");
        assert_eq!(json_str("\u{1}"), "\"\\u0001\"");
    }

    #[test]
    fn json_list_encodes_each_item() {
        assert_eq!(json_list(&[]), "[]");
        assert_eq!(
            json_list(&["a".to_string(), "b".to_string()]),
            "[\"a\",\"b\"]"
        );
    }

    #[test]
    fn issue_summary_has_no_needs_review_field() {
        let now = "2026-10-08T09:00:00Z";
        let mut issue = IssueFile::new(
            "IAM-1",
            "Title",
            tissue_core::human::IssueStatus::Open,
            "b",
            now,
        )
        .unwrap();
        assert!(!issue_summary_json(&issue).contains("needsReview"));
        issue
            .add_tag(tissue_core::human::NEEDS_REVIEW, now)
            .unwrap();
        // The tag is the single source of truth; no derived boolean field.
        assert!(issue_summary_json(&issue).contains("\"needs-review\""));
        assert!(!issue_summary_json(&issue).contains("needsReview"));
    }
}
