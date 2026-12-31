# Tissue — Pre-Exposure Security Review (2026-12-31) — internet threat model

Reviewed commit: `79dfb36` (main, v0.1.13). Reviewer: Tester (issue #278). Scope:
`src/tissue-cli/src/serve.rs` (HTTP core + all API routes), `src/tissue-cli/src/api_write.rs`,
`src/tissue-core/src/tokens.rs`, `src/tissue-core/src/config.rs`, `src/gui/app.ts`,
`deploy/`. Threat model: the box is behind a TLS reverse proxy (#277) and the service
must survive anonymous internet traffic. Prior review: `2026-11-05-third-party-code-review.md`.

Static review; CI on the reviewed head is green (push run 52937764275), and the
#193/#194/#195/#196 hardening landed since the last review was verified in code.

## Verdict

**FAIL for exposure today — one HIGH open finding (#279) plus the design gap that
#275/#276 exists to close (tokenless public reads).** The HTTP core is otherwise in
good shape (caps, chunked refusal, constant-time compares, sanitized errors). Gate:
#277 may proceed only after #279 is fixed (or owner-accepted) AND #276's accounts
land with reads behind auth, and this review is re-run on that head.

## Findings

### 1. 🔴 HIGH — Pre-auth slow-client DoS: no socket timeouts + hard 64-thread cap (#279)

`serve.rs` never calls `set_read_timeout`/`set_write_timeout` on accepted sockets, and
`run()` caps live handler threads at `MAX_CONNECTIONS = 64` (`serve.rs:124`). Every
response is `Connection: close`, so one thread per connection. A client that opens a
socket and trickles a partial request line holds a thread forever; 64 such connections
permanently 503 the service — no token required.

**Repro (box):** `for i in $(seq 1 64); do (exec 3<>/dev/tcp/127.0.0.1/7323; printf 'GET /api/meta HTTP/1.1\r\n' >&3; sleep 600) & done; curl -m 5 http://127.0.0.1:7323/api/meta` → hang/503 while sleepers live.
**Fix:** read+write timeouts on accept (e.g. 30s), optionally per-peer connection cap.

### 2. 🔴 HIGH (design, closed by #276) — all GET reads are tokenless

`api_route`: reads are deliberately tokenless ("loopback-only, tokenless" comment,
`serve.rs:371`). Under a proxy this makes the whole issue repo world-readable
(issues, records, proposals, whitelisted config view). This is the gap the accounts
work (#275 ADR → #276) closes; **exposure must wait for #276 with reads behind
session/bearer auth**, re-reviewed on that head.

### 3. 🟡 MEDIUM — no rate limit / lockout / audit log on failed bearer auth (#280)

Failed auth → bare 401 (`require_bearer_actor`). Tokens are 256-bit /dev/urandom
(`tokens.rs:122`), so brute force is infeasible, but silent internet probing should
be throttled (429) and logged (without token material).

### 4. 🟡 MEDIUM — no Cache-Control on API responses (#281)

`write_response`/`respond_json` emit no cache headers. With a proxy in front (#277),
`/api/*` must be `Cache-Control: no-store` (server-side and in the proxy config).

### 5. 🟡 MEDIUM — legacy plaintext `api_token:` in git-tracked config.yml (#282)

Pre-#159 repos carry a plaintext token in `.tissue/config.yml` (`legacy_plaintext_token`,
`tokens.rs:421`). GET /api/config omits it and the GUI never sees it, but at rest it is
plaintext in a tracked file. `install.sh --expose` must require migration to the
hash-only `secrets.yml` store first.

### 6. 🟢 LOW — missing security headers; meta leaks repo_path (#283)

No CSP / X-Frame-Options / X-Content-Type-Options on GUI responses; `/api/meta`
(tokenless) includes the server's absolute `repo_path`. Add headers (server or
proxy), drop/gate `repo_path`.

## Verified-good (checked in code, not assumed)

- **Request caps (#193):** request line 8 KiB, headers ≤100 / 16 KiB total,
  `Transfer-Encoding: chunked` refused outright, conflicting Content-Length rejected,
  body ≤ 1 MiB default (`TISSUE_MAX_BODY_BYTES`), 503 when 64 handlers busy.
- **Auth compare:** `constant_time_eq` on token hashes and legacy plaintext
  (`tokens.rs:117`, `serve.rs:715`); tokens 32 random bytes base64url.
- **Actor bound to token:** `require_bearer_actor` → `actor_from_token` — the
  2026-11-05 HIGH finding #1 (self-asserted `actor` in the request body) is fixed;
  write routes are POST-only, GET on them → 405 with guidance.
- **Path handling:** issue ids charset-guarded (`valid_issue_id`) before any
  `issues_dir.join(id)`; static assets are embedded (`include_str!`) and
  `static_route` rejects `..`/dot-segments; no raw-file/attachment endpoints.
- **Secrets:** `secrets.yml` gitignored (#169) and never served; `GET /api/config`
  returns the whitelisted view with `api_token` always omitted (`SECRET_KEY`);
  `GET /api/tokens` lists masked metadata only, secret returned exactly once on POST.
- **Error hygiene (#196):** API errors sanitized (no fs paths/tokens), details to stderr.
- **GUI XSS:** `renderMarkdown` escapes first (`esc()`), links restricted to
  `https?://` with quotes escaped + `rel="noopener noreferrer"`, code blocks escaped;
  no `javascript:` vector; no SSE/websocket endpoints exist.
- **Proxy-trust:** server never reads `X-Forwarded-*` — no spoofing surface in code
  (proxy must still set its own trust rules).
- **PUT /api/config** is whitelist-only, token-protected.

## AC status

- Review doc: this file. Issues filed for all findings: #279 (HIGH), #280, #281,
  #282 (MEDIUM), #283 (LOW).
- **Zero high/critical open findings: NOT yet** — #279 open + reads-not-authed
  (by design until #276). Re-run this review on the #276 head before #277 cutover.
- Tester verdict on #278: FAIL (interim) — posted on the issue.

Refs #278, Refs #277, Refs #276, Refs #275, Refs #279, Refs #280, Refs #281, Refs #282, Refs #283, Refs #232

## Addendum — re-audit on the #276 accounts head (`3dff0ec`, PR #291), 2026-12-31 ~18:50Z

Re-ran the #278 checklist against the accounts implementation. Result: **PASS, zero high/critical open.**

- Sessions: 256-bit ids from /dev/urandom, **SHA-256-only at rest** (`.tissue/sessions.yml`), constant-time CSRF compare (`constant_time_eq`), per-session CSRF token cap, idle + absolute expiry with pruning, concurrent-session cap, logout/revoke (`accounts.rs`).
- Passwords: argon2id, random 16-byte salt, dummy-verify on unknown user/invalid input (no enumeration, timing-equalized); password policy (non-empty, ≤1024 B, no control chars).
- Cookie: `HttpOnly; Secure; SameSite=Strict; Max-Age=86400` (`serve.rs` `session_cookie`).
- CSRF: required on **every non-GET** (`x-csrf-token` header, hashed per session).
- Login: `(IP, username)` lockout via the #280 limiter → 429 + Retry-After, reset on success, audit events (`login_ok/login_failure/login_lockout`), generic 401.
- **Reads now require session-or-bearer** (`require_read_access`) — the tokenless-reads design gap from the interim FAIL is closed. `/api/login`, `/api/logout`, `/api/meta` remain public.
- Secrets hygiene: `.tissue/accounts.yml`, `.tissue/sessions.yml`, `.tissue/secrets.yml`, `**/*.tmp` all gitignore-enforced (writes refused if missing); `deploy/exposure-preflight.sh` denies exposure with non-argon2id password entries or tracked secret files.
- New deps (argon2 & co.) pass `cargo audit` on the PR head (CI run 52987276339).
- Local: accounts tests 4/4 (core) + 5/5 (cli) + serve 17/17 on `3dff0ec`.
- LOW note: `Secure` cookie over plain-HTTP loopback dev relies on browsers treating localhost/127.0.0.1 as trustworthy — fine in practice; documented here.

Gate for #277: with #291 merged and main green, the pre-exposure review stands at **zero high/critical open**. Refs #278, #276, #291
