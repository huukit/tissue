# ADR-004: Multi-user accounts and internet exposure

- **Status:** accepted, owner-signed 2026-12-31 (reopens decision 10 / #85)
- **Context:** decision 10 deferred OAuth2 "until a real multi-user team requirement AND serve exposure beyond loopback+tunnel exist". On 2026-12-31 the owner directed both: full user accounts and internet exposure are required before the dogfood switch (#3). This ADR supersedes the deferral.
- **Decision:**
  1. **Human accounts = username + password.** Passwords stored as argon2id hashes in `.tissue/secrets.yml` (or sibling accounts file) — never committed (#169). Sessions: server-side session ids in `HttpOnly; Secure; SameSite=Strict` cookies, plus a CSRF token required on all cookie-authed non-GET requests. Login endpoint rate-limited with lockout; generic errors on failure. `tissue account add/remove/list/passwd` CLI. **No OAuth2** — keeps the single-binary, single-box shape (ADR-002).
  2. **Agents keep static bearer tokens** (#80/#174), scoped and revocable; actor strings on commits unchanged (`human:<name>` / `agent:<id>`).
  3. **Internet exposure = TLS reverse proxy only.** `tissue serve` stays bound to 127.0.0.1 and refuses non-loopback binds without an explicit `--bind` flag + warning. The box runs **Caddy** (inbound 443, Let's Encrypt) proxying to 127.0.0.1:7323 with rate limits, body caps, and security headers (HSTS, nosniff, XFO, CSP). `deploy/install.sh --expose <hostname>` installs it idempotently. (Cloudflare Tunnel remains the no-open-ports alternative if the box loses inbound 443.)
- **Gates before exposure cutover (#277):** #276 accounts implemented + Tester PASS; #278 pre-exposure security review re-run on that head with zero high/critical open findings (#279 HIGH slow-client DoS fixed first); #149 repo rules enabled by the owner in GitHub Settings (PO token cannot create rulesets).
- **Consequences:** serve gains session/CSRF machinery; reads move behind auth once accounts exist; deploy gains a second unit (caddy) managed by install.sh; threat model changes from loopback to internet — all future reviews use the internet model (see `operations/project/reviews/2026-12-31-internet-exposure.md`).

Refs #275, #276, #277, #278, #279, #149, #3, #85, #80, #232
