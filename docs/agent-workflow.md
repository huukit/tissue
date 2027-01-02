# Agent workflow: operating a tissue repo

How an AI agent works in a standalone tissue issue repo without writing the
human format directly. The workflow is CLI-first, but the current build has one
important deviation from #3's CLI-only goal: **there is no CLI command for
appending an arbitrary working record**. Plan/observation/attempt/result/
blocker appends require the authenticated HTTP API. Do not claim a 100%
CLI-only agent loop until that deviation is resolved or explicitly accepted.

See the [dogfood cutover runbook](../operations/project/DOGFOOD-RUNBOOK.md) for
import and cutover commands and the [CLI reference](cli-reference.md) for the
complete command reference.

## Setup, tokens, and actor identity

A human issues a managed token labeled for the agent. Run this in the issue
repo (or add `--repo "$HOME/tissue-issues"`):

```sh
tissue token issue --label agent:dev-1
tissue token list
```

The secret is printed once; only its SHA-256 hash is stored in the managed
`tokens:` block in `.tissue/config.yml`. Provide the secret to the agent
through its secret store as `TOKEN`, never in the repo, tickets, chat, or
command arguments. The
API header is `Authorization: Bearer $TOKEN`. Token issue/revoke is one commit;
revocation fails closed immediately (#159).

Actor rules:

- On the API, the workflow actor is derived **server-side from the resolved
  bearer token's label** (#192). Use an `agent:dev-1` token for `agent:dev-1`.
  A client-supplied body `actor` is display-only and never drives routing.
- An agent-labeled token creates creation proposals and field proposals; it
  cannot approve or reject. Humans decide.
- `TISSUE_API_TOKEN` environment overrides and legacy plaintext tokens are
  operator-held and map to `human:` actors. Do not use them as agent identity.
- On the CLI, `--actor agent:dev-1` is a **trusted local asserted identity**,
  not an authenticated identity. Agents must not use `--actor human:*` and must
  not run CLI `approve` or `reject`. API #192 enforcement does not protect
  local CLI usage; repository rules and host access are the boundary there.

Before the first account exists, API reads are tokenless and writes require a
bearer token. After the first account, API reads require session-or-bearer.
Browser session writes require `X-CSRF-Token`; bearer writes are CSRF-exempt
and take precedence. Static assets, `/api/meta`, and `/api/me` remain public for
login. The curl examples below use loopback only and always send the agent
bearer token, so they work in either mode.

## The four-case contract (#139)

| Action | Who | What happens |
|---|---|---|
| Create an issue | agent | `POST /api/issues` authenticated by an **`agent:*` bearer token** → **creation proposal**: draft in `agent.jsonl`, shown `(pending proposal)` / `[awaiting decision]` in the list (stored tag `needs-review`); `issue.md` is written only on human approval |
| Create an issue | human | `tissue create TIS-42 "Title"` (or GUI “+ New issue”) → `issue.md` immediately; first `sync` establishes the AI baseline |
| Edit the human format | human | edit `issue.md`, then `tissue sync TIS-42 --summary "reason" --actor human:alice` → field-level diff recorded in a `human-sync` record |
| Edit the human format | agent | `tissue propose … --actor agent:dev-1` or `POST /api/issues/TIS-42/propose` with an agent token → proposal + `needs-review`; a human approves/rejects |

**An agent never writes `issue.md`** — not edits, not creation. That is
decision 4. The API enforces proposal-only behavior structurally for
`agent:*` token actors; the trusted local CLI relies on the host/repository
rules described above.

## Daily agent loop

Run from the issue repo. `TIS-42` and `TIS-43` are examples.

```sh
cd "$HOME/tissue-issues"
tissue pull
tissue list --all
tissue show TIS-42

# Read the working stream (the GUI timeline uses the same data):
curl --fail --silent --show-error \
  -H "Authorization: Bearer $TOKEN" \
  http://127.0.0.1:7323/api/issues/TIS-42/records | jq .

# Append an observation through HTTP; current CLI has no record-append command:
curl --fail --silent --show-error -X POST \
  http://127.0.0.1:7323/api/issues/TIS-42/records \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"data":{"type":"observation","summary":"root cause: example","evidence":"src/file.rs:42"}}'

# Create a draft through the agent-token API; no body actor is needed:
curl --fail --silent --show-error -X POST \
  http://127.0.0.1:7323/api/issues \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"id":"TIS-43","title":"Example agent-created draft","body":"Draft body"}'

# Propose a human-format change (stale-safe: refused if the field moved):
tissue propose TIS-42 --field status --current open --proposed in-progress \
  --rationale "work started" --actor agent:dev-1

# Equivalent API proposal; identity still comes only from the token:
curl --fail --silent --show-error -X POST \
  http://127.0.0.1:7323/api/issues/TIS-42/propose \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"field":"status","current":"open","proposed":"in-progress","rationale":"work started"}'

tissue push
```

Record `data` is a tagged object. Besides `observation` with `summary` and
optional `evidence`, agent-writable working records include `plan` (`goal`,
optional `steps`), `attempt` (`action`, `outcome`, optional `detail`), `result`
(`summary`, optional `artifacts`), and `blocker` (`reason`). Unknown fields are
rejected. The low-level append endpoint also accepts `proposal` records, but
agents should use the dedicated create/propose commands above rather than
hand-building workflow records. Approval, rejection, human-sync, and agent-run
are core-only; the append endpoint rejects them.

The human decides in the GUI queue or with the trusted CLI:

```sh
tissue approve TIS-42 prop-01 --actor human:alice
tissue reject TIS-42 prop-01 --reason "not started yet" --actor human:alice
```

Agents must not run those commands. Rejections carry a reason in the stream —
**rejections are data: do not blindly re-propose the same change** (core loop
rule 4). Proposal fields currently accepted by the CLI/API are `title`,
`summary`, `status`, `release`, `type`, and `parent`. Status values are `open`,
`in-progress`, `review`, `done`, and `rejected`; `closed` is an alias for
`done`.

## Sync and the agent hook (#137)

Sync is the **human-edit → AI-stream handoff**, not an agent editing shortcut.
When a human presses Sync (CLI `tissue sync` or the GUI button), tissue records
the exact field-level diff in a `human-sync` record and — if an `agent:` block
is configured (GUI Settings) — runs that agent command with a JSON envelope
`{issue, revision, changes, stream_tail}` on stdin, with cwd set to the issue
repo. The outcome (exit code / timeout / duration) is appended as an
`agent-run` record.

**Read the latest `human-sync` before acting** — it invalidates prior plans. If
you are the configured agent, append your working records via the HTTP API and
exit 0 on success; non-zero exit or timeout is recorded, never fatal to the
sync. Agents do not forge `human-sync` or `agent-run` records.

## State you can rely on

- `tissue list` shows derived **last touch** per issue (#138), computed from
  the stream rather than stored in front matter:
  - `[ai-proposal]`: a creation or field proposal is awaiting decision;
  - `[synced]`: the latest stream event is a `human-sync` reconciliation;
  - `[human]`: anything else, including direct human edits, approvals, or no
    stream.
- Pending rows also show `[awaiting decision]`; the stored tag/API field stays
  `needs-review`. Pending create-proposals have no `issue.md` yet and list as
  `(pending proposal)` (#154, #210).
- Each normal issue/workflow mutation is exactly one git commit: create,
  record append, propose, approve, reject, and sync. An agent-invoking sync
  adds a separate `agent-run` commit. `git log` in the issue repo is the audit
  trail; import batches are the documented exception.
- Managed token issue/revoke is one commit. Each account add/passwd/remove
  creates an actor-attributed empty audit commit; first-time account setup can
  add a separate path-limited `.gitignore` convergence commit. Secret files are
  never staged.

## GitHub import behavior (#162)

`tools/import_github_issues.py` is **dry-run by default**. It writes no issue
repo and emits the full JSON report to stdout unless `--report PATH` is given.
Real mutations require explicit `--write`:

```sh
cd "$HOME/src/tissue"
scratch=$(mktemp -d)

# Dry-run: no "$scratch/repo" is created; report goes to the named file.
tools/import_github_issues.py --repo huukit/tissue --all \
  --out "$scratch/repo" --id-prefix TIS \
  --report "$scratch/report.json"
jq '{counts,by_state,dropped_labels,failures,skipped}' "$scratch/report.json"

# Real import into an initialized tissue repo; comments are preserved.
tools/import_github_issues.py --repo huukit/tissue --all \
  --out "$HOME/tissue-issues" --id-prefix TIS --write \
  --report "$scratch/write-report.json"

# Replacement is deliberate and requires both flags.
tools/import_github_issues.py --repo huukit/tissue --all \
  --out "$HOME/tissue-issues" --id-prefix TIS --write --force \
  --report "$scratch/force-report.json"
```

Requested ids are deduplicated. Re-import skips existing ids and creates no
commit when nothing changed. `--force` is valid only with `--write`; force
replacement also removes a stale `agent.jsonl` when the source issue no longer
has comments. List-shaped and fixture dict-shaped comment payloads are
supported. See the cutover runbook for why the comment-preserving Python path
is distinct from Rust `tissue init --from-github`.

## Multi-machine

`tissue pull` before you work, `tissue push` after — rebase-only, no merge
commits (#110). On a conflicting rebase, tissue aborts and names the issue ids;
resolve with plain git, then pull/push again. Never use a force-push without
the repository owner's explicit approval.
