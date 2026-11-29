# gui-dioxus — the #188 Dioxus trial (never merges to main as-is)

UI-only replica of the tissue GUI as a **pure API client** (ADR-002): it
consumes `GET /api/*` exactly like `src/gui/app.ts`, with zero feature and
zero API changes. Scope of this scaffold: the issue list view
(`GET /api/issues`) — detail tabs, review queue, releases, projects, and
settings are staged as follow-up commits on this branch.

Build (wasm): `cargo check --target wasm32-unknown-unknown` (CI job
`wasm-trial` in `.github/workflows/ci.yml` keeps this green on PRs that touch
`gui-dioxus/`). Bundling/serving (trunk + `tissue serve` static mount) is
decided at adoption time, not during the trial.

Adoption gate (owner review on the box, recorded in ADR-003): all current
views reproduced 1:1, e2e equivalents green against the same API, bundle
size/cold-load acceptable on loopback. If rejected: branch deleted, the
vanilla GUI continues.
