# CLI reference

Every command supports the global flag:

| Flag | Meaning |
|---|---|
| `--repo <DIR>` | Path to the tissue repository (the directory containing `.tissue/`). Defaults to the current directory. |

---

## `tissue init`

Initialize a tissue repository: create the `.tissue/` structure,
optionally configure a remote and/or import GitHub issues.

```sh
tissue init                                      # empty repo in current dir
tissue init --from-github huukit/tissue          # import a GitHub repo's issues
tissue init --remote /path/to/remote             # offline filesystem remote
tissue init --from-github huukit/tissue --dir ~/tissue-issues
```

Writes: a new git repo containing `.tissue/config.yml` (and
`.tissue/issues/…` when importing). Commits: `tissue init`,
`tissue init: config.yml`, plus one `create …` commit per imported issue.

| Flag | Meaning |
|---|---|
| `--project <NAME>` | Project name written to `.tissue/config.yml` (defaults to the directory name) |
| `--from-github <OWNER/NAME>` | Import existing issues from a GitHub repository as part of setup (needs `gh` authenticated); imports **all** issues incl. closed, idempotent (#162) |
| `--force` | Re-import over issue ids that already exist (default: skip — re-running an import is a no-op, #162) |
| `--remote <PATH>` | Configure a filesystem git remote at this path (fully offline); created if it does not exist |
| `--dir <DIR>` | Issue repository location (default: `<project>-issues/` under the current directory when a remote or import source is given, otherwise the current directory) |
| `--id-prefix <PREFIX>` | Tissue id prefix for imported issues (default: `IAM`) |
| `--dry-run` | Show what init would do, write nothing |

---

## `revision` (front matter)

Every human-format mutation bumps a monotonic `revision` field in `issue.md`.
Mutating commands (`propose`, `approve`, `reject`) capture the file content at
read time and refuse to write — exiting non-zero with
`conflict: issue changed while you were working — re-read it and retry` — if
the file changed on disk in between (e.g. another window or machine edited it).
Nothing is auto-resolved or clobbered: re-read the issue and re-run the command.
Older files without the field parse as revision 1.

## `tissue create <ID> <TITLE>` / `tissue create <ID> --title <TEXT>`

Create a new issue. `ID` must match `[A-Z]+-<number>` (e.g. `IAM-42`).
The title is positional or a `--title` flag — exactly one of the two.

```sh
tissue create DOC-1 "Write user guide"
tissue create DOC-2 --title "Proofread guide" --body "Body text, no editor."
tissue create OPS-7 "Fix deploy" --project ops     # sign to a project (#172)
tissue create IAM-10 "Login flow" --type feature    # types per #211
tissue create IAM-11 "Fix login redirect" --type bug --parent IAM-10
tissue create IAM-12 "Deploy notes" --summary "Short paragraph for humans, distinct from the title"   # #250
```

`--project <NAME>` signs the issue to a project from `.tissue/config.yml`;
the id prefix must match that project's prefix (mismatch is a clear error,
never a silent re-prefixing — #176). Without `--project`, the configured
**default** project applies. A project is immutable after create: the id
prefix is the identity.

Without `--body`, an editor (`$EDITOR`, default `vi`) opens with the
issue template. Writes: `.tissue/issues/<ID>/issue.md`.
Commits: exactly one, `create <ID>: <TITLE>`.

| Flag | Meaning |
|---|---|
| `--title <TEXT>` | The issue title (alternative to the positional form; exactly one required) |
| `--body <TEXT>` | Issue body text; created as-is instead of opening the editor |
| `--project <NAME>` | Project to sign the issue to (id prefix must match its configured prefix) |
| `--type <TYPE>` | Issue type (#211): `feature`, `task` (default), or `bug` |
| `--parent <ID>` | Parent feature id (#211): must exist and be a feature; only `task`/`bug` may have one |
| `--summary <TEXT>` | Summary paragraph (#250): distinct from the one-line title; multi-line allowed; shown by `show`, the API, and the GUI, and matched by `--search` |

---

## `tissue list`

List issues; issues awaiting a human decision are flagged `[awaiting decision]`
(display label per #210 — the stored tag and API field remain `needs-review`). A pending
agent create-proposal (directory with a stream but no `issue.md` yet,
#139) is listed as `<ID>  (pending proposal)  <draft title>  [ai-proposal] [awaiting decision]`
— no warning; after approval it becomes a normal row (#154).

```sh
tissue list
tissue list --status open
tissue list --status done          # `closed` still works as an alias for `done`
tissue list --type bug             # #211
tissue list --project iam
tissue list --all
tissue list --search cookie        # #212: id/title/body/tags/type/parent/status, case-insensitive
```

Read-only.

| Flag | Meaning |
|---|---|
| `--status <STATUS>` | Show only issues with these statuses — the full #211 enum: `open`, `in-progress`, `review`, `done`, `rejected` (`closed` is accepted as an alias for `done`) |
| `--type <TYPE>` | Show only issues of this type (#211): `feature`, `task`, or `bug` |
| `--project <NAME>` | Show only issues of one project — a name mapped to an issue-id prefix in `.tissue/config.yml` (see below); unknown names fail with a clear error |
| `--all` | Explicitly list every issue in the repo, across all projects (listing all projects is already the default) |
| `--search <QUERY>` | #212: case-insensitive substring over id, title, body, tags, type, parent, status, release — the same matcher as `GET /api/issues?q=` and the GUI search box, so all three return identical results; combinable with `--status`/`--type`/`--project` |

---

## `tissue pull`

Fetch the remote and rebase onto it — never a merge commit (#110).

```sh
tissue pull
```

On a textual conflict: aborts the rebase (tree untouched), names the affected
issue ids, and tells you to resolve manually with plain git.

---

## `tissue push`

Push to the remote — fast-forward only (#110).

```sh
tissue push                       # plain fast-forward
tissue push --force-with-lease    # after your history was rebased
```

After `tissue pull` rebased your local commits, the plain push is usually
still a fast-forward of the remote; `--force-with-lease` is the correct form
when the remote moved again mid-rebase.

---

## Projects (multi-project repos)

A repo can hold several projects at once: a **project** is a named grouping of
issue-id prefixes (`IAM`, `VER`, …). The mapping lives in `.tissue/config.yml`,
written by `tissue init` (the init prefix becomes the first project) and
extendable by hand:

```yaml
project: e2e
projects:
  e2e: IAM
  second: VER
```

`tissue list --project <name>` and `tissue serve --project <name>` filter by
that prefix; `tissue list --all` lists everything. The default project name
from `init --project <NAME>` doubles as the first key. No schema change: an
issue's project is simply its id prefix.

Manage the mapping with `tissue project` (no hand-editing):

```sh
tissue project list                # name -> prefix, default marked
tissue project add second VER      # add (or overwrite) a mapping
tissue project remove second       # refuse while issues with VER- exist
tissue project remove second --force
```

Every `add`/`remove` is one git commit in the issue repo. `add` refuses a
prefix already mapped to a different name; `remove` refuses while issues with
the project's prefix exist (override with `--force`) and always refuses for
the default `project:` entry. Prefixes are uppercase ASCII letters (the
`[A-Z]+` of issue ids); project names are letters, digits, `-` or `_`.

---

## `tissue show <ID>`

Print one issue: front-matter fields (`id`, `title`, `summary` (#250),
`type`, `status`, `parent`, `release`, `tags`, …) and body. Read-only.

```sh
tissue show IAM-42
```

---

## `tissue sync <ID> --summary <TEXT>`

Record a human edit in the AI stream. Run this **after** editing
`issue.md` — tissue computes the exact field-level changes since the last
sync (title/summary/type/status/parent/release/tags/body) and records them in the
`human-sync` record, together with a snapshot of the human format at sync
time (the next sync's baseline). Agents reconcile from that data, never
from raw diffs.
Commits: exactly one, `sync <ID>: <summary>`. If nothing changed since the
last sync, the command reports `nothing to sync` and makes no record and
no commit.

If an `agent:` block is configured in `.tissue/config.yml` (see
[Agent connection](#agent-connection) below), sync additionally **invokes
the configured agent**: the command runs with the issue repo as its working
directory, receives a JSON envelope `{issue, revision, changes,
stream_tail}` on stdin, and its outcome (exit code, timeout, duration) is
appended as an `agent-run` record with one more commit. A failing or
hanging agent never fails the sync itself — the failure is recorded as
data. With no `agent:` block, sync stays record-only.

```sh
tissue sync IAM-42 --summary "rewrote acceptance criteria"
tissue sync IAM-42 --summary "..." --actor human:tuomas
```

| Flag | Meaning |
|---|---|
| `--summary <TEXT>` | One-line summary of what you changed and why (required) |
| `--actor <ID>` | Human identity recorded in the stream and commit (default `human:local`) |

---

## Agent connection (`agent:` in `.tissue/config.yml`) (#137)

The `agent:` block configures the command that `tissue sync` and the GUI's
**Sync** button invoke after recording the human edit. The file is
git-tracked and holds **no secrets** — API tokens stay in the environment.

```yaml
project: e2e
agent:
  command: "claude"             # executable resolved on the serve host's PATH
  args: ["-p", "sync {issue}"]  # {issue} is replaced with the issue id
  timeout_sec: 120              # wall-clock timeout; the agent is killed on expiry
  env: {}                       # extra env for the agent process (TISSUE_API_TOKEN is never passed)
```

Missing `agent:` block = sync behaves record-only (backwards compatible).
The spawned process always runs with the issue repo as cwd; the API token
is never in its argv or environment, and nothing is logged from it beyond
a capped stderr tail in the `agent-run` record.

### HTTP endpoint mode (#169, STATE.md decision 13)

Instead of a local command, the agent can be an HTTP endpoint
(OpenAI-compatible style). `mode: http` adds `endpoint`, `model`, and
`api_key_ref`:

```yaml
agent:
  mode: http                    # "command" (default, v0.1.5 configs) or "http"
  endpoint: "http://127.0.0.1:8080/v1/chat/completions"
  model: "mistral-large-latest" # sent in the envelope's model field
  api_key_ref: mistral          # a NAME, never the key itself
  timeout_sec: 120
```

On sync, tissue POSTs the usual JSON envelope (`issue`, `revision`,
`summary`, `changes`, `stream_tail`, plus `model`) to the endpoint with
`Authorization: Bearer <key>`. The key is resolved at call time from, in
order: an `env:VAR_NAME` reference, an entry in the **gitignored**
`.tissue/secrets.yml` (e.g. `mistral: "sk-…"`), or the `TISSUE_AGENT_API_KEY`
env var. The key never appears in `config.yml`, the agent stream, commits,
or logs. `tissue init` writes a `.gitignore` covering `.tissue/secrets.yml`,
`.tissue/accounts.yml`, `.tissue/sessions.yml`, and `**/*.tmp`.
`PUT /api/config` rejects any literal secret under the `agent:` block
(e.g. `api_key:`) with 400; `GET /api/config` scrubs secret-named keys, so
only the reference is ever visible. HTTP failures (401, timeouts,
connection errors) are recorded as a failed `agent-run` record — the sync
itself never fails. Note: this build ships no TLS, so `https://` endpoints
are accepted in config but reported as unsupported at run time — use
`http://` or a local TLS-terminating proxy. For a hosted agent such as
Mistral, point `endpoint` at a local proxy forwarding to
`https://api.mistral.ai/v1/chat/completions` (the Settings page shows this
example inline, #205).

The same settings are viewable and editable in the GUI under **Settings**
(mode toggle, endpoint/model/key-reference, write-only key field with
show/hide) via `GET /api/config` (whitelisted keys only — `api_token` is
never returned) and `PUT /api/config` (write-auth rules above; non-whitelisted
keys are rejected, one commit per change).

---

## `tissue propose <ID> --field <F> --current <V> --proposed <V>`

Propose a change to an issue's human format for review. Fails safe if
the field no longer has the `--current` value (stale proposals are
refused). Tags the issue `needs-review` and appends the proposal to
`agent.jsonl`. Commits: exactly one.

```sh
tissue propose IAM-42 --field status --current open \
  --proposed in-progress --rationale "work started" --actor agent:dev-1
```

| Flag | Meaning |
|---|---|
| `--field <FIELD>` | Field to change: `title`, `status`, `release`, `type`, or `parent` (#211). `status` accepts: `open`, `in-progress`, `review`, `done`, `rejected` — workflow transitions are enforced when the proposal is approved |
| `--current <VALUE>` | The value the field currently has (stale proposals are refused) |
| `--proposed <VALUE>` | The value the field should have |
| `--rationale <TEXT>` | Why the change is right, recorded for the human reviewer |
| `--actor <ID>` | Agent identity recorded in the stream and commit (default `agent:local`) |

---

## `tissue approve <ID> <PROPOSAL_ID>`

Approve a pending proposal: applies the edit to `issue.md`, appends the
decision record, and clears `needs-review`. Commits: exactly one.

```sh
tissue approve IAM-42 prop-01
```

| Flag | Meaning |
|---|---|
| `--actor <ID>` | Human identity recorded in the stream and commit (default `human:local`) |

---

## `tissue reject <ID> <PROPOSAL_ID> --reason <TEXT>`

Reject a pending proposal: records the reason so agents can learn from
it, and clears `needs-review`. Rejections are data, not errors.
Commits: exactly one.

```sh
tissue reject IAM-42 prop-01 --reason "premature: work not started"
```

| Flag | Meaning |
|---|---|
| `--reason <TEXT>` | Why it is rejected (required) |
| `--actor <ID>` | Human identity recorded in the stream and commit (default `human:local`) |

---

## `tissue serve`

Serve the local viewer (GUI) on `127.0.0.1`. **Loopback-only by default:
internet exposure happens only through the TLS reverse proxy** installed by
`deploy/install.sh --expose <hostname>` (#277); a non-loopback `--bind`
requires the explicit flag and prints a loud warning. Before the
first human account exists, reads are tokenless and writes use bearer tokens.
Afterwards, reads require a session or bearer token, and cookie-authenticated
writes also require CSRF (see [Accounts, sessions, and CSRF](#accounts-sessions-and-csrf-276)).
Stop it with Ctrl-C.

```sh
tissue serve                 # http://127.0.0.1:7323
tissue serve --port 8080
tissue serve --bind 127.0.0.1   # explicit loopback (no warning)
tissue serve --project iam   # filtered viewer
```

| Flag | Meaning |
|---|---|
| `--port <N>` | Port to listen on (default `7323`) |

Request limits (all enforced before authentication, #193): request bodies are
capped at 1 MiB — override with the `TISSUE_MAX_BODY_BYTES` env var; a larger
`Content-Length` is rejected with `413` before any allocation, a missing or
invalid `Content-Length` on POST/PUT with `400`, `Transfer-Encoding: chunked`
with `411`, and oversized request lines/header blocks with `400`/`431`.

Accepted sockets have 30-second read and write timeouts so partial pre-auth
requests cannot hold all 64 connection handlers indefinitely (#279). Set
`TISSUE_SOCKET_TIMEOUT_SECS` to a positive integer to override the default.

Write endpoints and `/api/tokens` allow 100 requests per minute per client IP
before authentication. Failed bearer auth is limited to 10 failures per
15-minute rolling window per IP before `429` responses with `Retry-After`.
Set `TISSUE_LOGIN_MAX_FAILURES` and `TISSUE_LOGIN_WINDOW_SECS` to positive
integers to override those failure-limit defaults. Failures and lockouts are
audit-logged to stderr without token material (#280).

Login failures use the same failure window with independent per-(IP, username)
buckets. Successful login resets that bucket.

### Accounts, sessions, and CSRF (#276)

- `POST /api/login` with `{"username":"alice","password":"…"}` returns a
  session cookie and a CSRF token. Failures are generic `401` responses and
  are rate-limited; successful login resets the failure bucket.
- `GET /api/me` is public and reports `{authenticated, accounts_enabled}`.
  A valid session also returns its username and an additional CSRF token;
  up to four recent CSRF hashes per session allow independent browser tabs.
- `POST /api/logout` requires the session cookie and `X-CSRF-Token`, revokes
  the server-side session, and clears the cookie.
- Once the first account exists, every other API read requires a session or
  bearer token. Static GUI assets, `/api/meta`, and `/api/me` remain public so
  the login screen works. Cookie-authenticated non-GET requests require
  `X-CSRF-Token`; bearer-authenticated requests are exempt.
- The `tissue_session` cookie is `HttpOnly; Secure; SameSite=Strict; Path=/`.
  `Secure` is always set, so interactive login is intended for the TLS reverse
  proxy rather than plain HTTP. Session ids and CSRF tokens are stored only as
  SHA-256 hashes in gitignored `.tissue/sessions.yml` and survive restarts.
- Sessions default to 8-hour idle expiry, 24-hour absolute expiry, and 64
  concurrent sessions. Override with positive `TISSUE_SESSION_IDLE_SECS`,
  `TISSUE_SESSION_ABSOLUTE_SECS`, and `TISSUE_SESSION_MAX` values.
- Login/logout audit events go only to stderr with UTC, IP, and actor — never
  passwords, hashes, session ids, or CSRF tokens, and never as pre-auth repo
  mutations (#280). Local account CLI mutations create actor-attributed empty
  git audit commits while secret files remain untracked.

All responses include `Content-Security-Policy: default-src 'self'`,
`X-Frame-Options: DENY`, and `X-Content-Type-Options: nosniff` (#283). All
`/api/*` responses, including errors and `429` responses, include
`Cache-Control: no-store`; static GUI responses do not add `Cache-Control`
(#281).

---

## `tissue account <SUBCOMMAND>` (#276)

Manage human username/password accounts. Passwords are stored as argon2id
hashes in gitignored `.tissue/accounts.yml`; session ids and CSRF tokens are
stored only as SHA-256 hashes in gitignored `.tissue/sessions.yml`. Agent API
keys remain in `.tissue/secrets.yml`. All three secret files and `**/*.tmp`
are covered by `.gitignore`, and secret files are written atomically with mode
0600 and never staged.

```sh
tissue account add alice --actor human:tuomas
tissue account list
tissue account passwd alice --actor human:tuomas
tissue account remove alice --actor human:tuomas
```

`add` and `passwd` prompt for the password without echo; automation can use
`TISSUE_ACCOUNT_PASSWORD` instead of an argv field. `list` prints only
usernames and creation timestamps, never password hashes. `add`, `passwd`, and
`remove` create actor-attributed empty audit commits; `passwd` and `remove`
also revoke that user's active sessions. First-time setup converges any
missing secret/tmp `.gitignore` entries with a path-limited commit.

---

## `tissue token <SUBCOMMAND>` (#159)

Manage the write-API bearer tokens. Secrets are stored as SHA-256 hashes
only in `.tissue/config.yml` (`tokens:` block) — never plaintext.

```sh
tissue token issue --label human:tuomas   # prints the secret once; one commit
tissue token list                          # id, label, created; never the secret
tissue token revoke tok-01                 # revoked tokens fail closed (401)
tissue token rotate [--label rotated]     # #282: migrate a legacy plaintext api_token: line to hash-only, then issue a fresh secret (printed once)
```

The `TISSUE_API_TOKEN` env var remains as a bootstrap/override and takes
precedence; a legacy plaintext `api_token:` config line still works but is
reported by `token list` as a migration item — `tissue serve` warns at
startup while one remains, and `deploy/exposure-preflight.sh` refuses
internet exposure until it is rotated away (#282, #278). See
[API tokens](#api-tokens-159) below for the full resolution order.

---

## `tissue release <SUBCOMMAND>`

Release tracking over `.tissue/releases/<ver>/` (STATE.md decision 6):
each release carries the dual format like an issue — `release.md` (human)
plus an append-only `agent.jsonl` stream. The issue→release link lives
in the issue's `release` front-matter field; per-release lists are
derived from it, never stored twice.

### `tissue release create <ID> <TITLE>`

Create a new release (draft). `ID` is `v` + semver (e.g. `v1.2.0`).
Writes: `.tissue/releases/<ID>/release.md`. Commits: exactly one,
`release create <ID>: <TITLE>`.

```sh
tissue release create v1.2.0 "Second cut" --body "Goals and notes."
```

| Flag | Meaning |
|---|---|
| `--body <TEXT>` | Release notes / goals text (default: empty) |
| `--actor <ID>` | Human identity recorded in the commit (default `human:local`) |

### `tissue release list`

List every release: id, status (`draft` / `cut`), title.

### `tissue release show <ID>`

Print one release's front matter and body, plus its assigned issues —
derived from each issue's `release` front-matter field.

### `tissue release assign <ISSUE_ID> <RELEASE_ID>`

Assign an issue to a release: writes the `release` front-matter link on
the issue and appends an `assignment` record to the release's stream.
Commits: exactly one. Reassigning an issue that already has a release
fails — clear the link first (an empty `--proposed ""` on the field via
`propose`/`approve`).

### `tissue release cut <ID>`

Finalize a release: sets `status: cut` (close-out commit), appends a
`release-cut` stream record, and creates the git tag — the release id
*is* the tag name (`v1.2.0` id → `v1.2.0` tag; ids are `v`-prefixed by
validation). Cutting an
already-cut release fails. Commits: exactly one, `release cut <ID>`.
| `--project <NAME>` | Filter the viewer to one project (name → id prefix from `.tissue/config.yml`); the issues list and detail routes show only that project's issues |

### Config API (#137)

- `GET /api/config` — read-auth rules above apply to the **whitelisted** config view: `project`, `remote`, `agent`. `api_token` is never returned.
- `PUT /api/config` — write-auth rules above apply: a JSON object of top-level keys (`agent`, `remote`, `project`); `api_token` and any other key are rejected with 400 before anything is written. One `config update via api` commit per change. `{"agent": null}` removes the agent block (sync goes back to record-only).

### Meta API (#143)

`GET /api/meta` — tokenless read of product metadata:

```json
{"product": "tissue", "version": "0.1.4", "api_version": "v1",
 "license": "GPL-3.0-only",
 "license_url": "https://github.com/huukit/tissue/blob/main/LICENSE",
 "build": {"target": "x86_64-unknown-linux-musl", "profile": "release"}}
```

Absolute filesystem paths, including the former `repo_path` field, are never
returned (#283). `version` is the workspace version (the release workflow's
tag guard keeps tag == version, #88); `build.target` is the compile-time
target triple.
`api_version` is a constant (`v1`) bumped **only on breaking changes** to
the `/api/*` contract — clients should check it before relying on the API.
The GUI footer shows `tissue v<version> · API <api_version> · <license>`
on every view, fetched from this endpoint (with the compiled-in version as
fallback).

### Projects API (#135)

`serve` exposes the project mapping over HTTP — the same tissue-core
module as `tissue project`, so CLI and API cannot drift:

- `GET /api/projects` — read-auth rules above apply: `{"default": "e2e", "projects": [{"name": "e2e", "prefix": "IAM", "default": true}, ...]}`
- `POST /api/projects` — write-auth rules above apply: `{"name": "ops", "prefix": "OPS", "actor"?: "human:gui"}` → `201 {"created": true}` and one `project add: <name> -> <prefix>` commit; conflicts (duplicate prefix, remapping an existing name) → 409; invalid input → 400.

### Releases API (#173)

`serve` exposes release creation over HTTP through the same tissue-core
module as `tissue release create`, so CLI and API cannot drift:

- `GET /api/releases` — read-auth rules above apply: `[{ "id": "v1.0.0", "title": "…", "status": "draft", "created": "…", "updated": "…" }]`
- `GET /api/releases/<id>` — read-auth rules above apply: release front matter + derived assigned issues
- `POST /api/releases` — write-auth rules above apply: `{"id": "v1.2.3", "title": "…", "body"?: "…", "actor"?: "human:gui"}` → `201 {"created": "v1.2.3", "title": "…"}` and one `release create <id>: <title>` commit; the release starts as `draft` under `.tissue/releases/<id>/`. Duplicate id → 409; an id that is not `v`+semver → 400. The GUI's Releases view has a "+ New release" button wired to this endpoint.

### API tokens (#159)

Agent and legacy automation authenticate with bearer tokens; human browser
sessions use the same routes with the CSRF rules above. Managed tokens are
issued, listed, and revoked with `tissue token`:

```sh
tissue token issue --label human:tuomas    # prints the secret ONCE
tissue token list                           # id, label, created — never the secret
tissue token revoke tok-01                  # fails closed immediately
tissue token rotate                          # #282: legacy plaintext -> hash-only + new secret (pre-exposure)
```

Managed tokens are stored in `.tissue/config.yml` under `tokens:` as
**SHA-256 hashes only** — the plaintext secret is never written to the
git-tracked config, so no usable secret lands in history. Each issue/revoke
is one git commit. The comparison is constant-time (xor-fold over
equal-length inputs).

The token is resolved in this order on each write:

1. **`TISSUE_API_TOKEN` environment variable** (bootstrap/override):
   untracked by git, deployment-friendly — e.g. the systemd unit's
   `Environment=`/`EnvironmentFile=`.
2. **Managed `tokens:` entries** (hash-only) via `tissue token issue`.
3. **Legacy `api_token:` line in `.tissue/config.yml`** (pre-#159 repos):
   still works, but a plaintext token there lands permanently in history —
   the first `tissue token list` / `token issue` **migrates it automatically**
   to a hash-only `tokens:` entry and removes the plaintext line (one
   commit; the old secret keeps working). Prefer (1) or (2).

### Token visibility (#174)

The token *value* is shown exactly once — at issue time (CLI prints it, and
the Settings page's **API tokens** section shows it once with a copy button
after `POST /api/tokens`). Everywhere else it is masked or absent:

- `GET /api/tokens` (bearer-authed) lists `id`/`label`/`created` — never the
  secret, never even the hash; it also reports `legacy: true` while a
  plaintext `api_token:` line still exists.
- `POST /api/tokens {"label"}` → `201 {"id","label","secret"}` (the one
  showing); duplicate label → 409. `POST /api/tokens/<id>/revoke` → `200`,
  fails closed immediately; unknown id → 404.
- `GET /api/config` never includes `api_token` or the `tokens:` block.
- serve's startup note and logs never print a token value.

Absent/empty everywhere means the write API is disabled (explicit 503 on
every write attempt); a revoked or wrong token gets 401.


---

## `tissue dev-fixture` (#171, hidden test-data generator)

Creates an issue whose human and AI sides are deliberately out of sync, for
smoke passes. **Hidden and guarded**: refuses to run unless
`dev_fixtures: true` is set in `.tissue/config.yml`, so it can never touch a
real repo by accident.

```sh
tissue dev-fixture IAM-9 --scenario human-edited     # human edited, not synced
tissue dev-fixture IAM-9 --scenario agent-proposed   # proposal pending review
tissue dev-fixture IAM-9 --scenario both-changed     # conflict case
tissue dev-fixture IAM-9 --scenario agent-created-pending
tissue dev-fixture IAM-9 --scenario synced-clean --seed 42   # deterministic
```

See `docs/workflow.md` for the scenario semantics.
