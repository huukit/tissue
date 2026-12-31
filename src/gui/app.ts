/**
 * Tissue read-only issue viewer — frontend (#30 slice, #96 Stage 1 shell).
 *
 * Contract with the local server (see coordination issue #1):
 *   GET /api/issues        -> { issues: IssueSummary[] }
 *   GET /api/issues/:id    -> { issue: IssueDetail } | 404 { error }
 *   GET /api/releases      -> [{ id, title, status, created, updated }]
 *   GET /api/releases/:id  -> ReleaseDetail | 404 { error }  (Stage 2, #97)
 *   POST /api/releases     -> 201 { created, title } | 400/409/401 { error }  (#173)
 *
 * Stage 1 (#96): app shell with sidebar navigation
 * (Issues / Awaiting Decision / Releases), a project switcher derived from
 * issue-ID prefixes (honoring serve's --project filter when the server
 * already scopes the data), status filtering, and search — #212: the search
 * box queries GET /api/issues?q= so id/title/body/tags/type/status all
 * match; the list toolbar carries #211's status/type filter selects.
 * Releases and Awaiting Decision render placeholder views in this stage.
 *
 * Stage 4 (#99): human editing + sync — the first mutating controls.
 * Token lives in sessionStorage ONLY (never persisted server-side, never
 * logged); writes go through the token-protected API propose/sync
 * endpoints, and the #78 revision guard's stale-current refusals surface
 * as explicit "changed while you were editing" messages, never silent
 * overwrites. All user input is HTML-escaped before touching the DOM.
 * Markdown is rendered by a small, escape-first renderer: all input
 * text is HTML-escaped before tags are generated, so issue content
 * can never inject HTML (acceptance criterion 3, AGENTS.md §5).
 */

interface IssueSummary {
  id: string;
  title: string;
  /** #250: optional summary paragraph; null = absent (display falls back to title). */
  summary: string | null;
  /** #211: issue type (feature | task | bug). */
  type: "feature" | "task" | "bug";
  /** #211: workflow status; `closed` is migrated to `done` server-side. */
  status: "open" | "in-progress" | "review" | "done" | "rejected";
  /** #211: parent feature id, if the issue belongs to a feature. */
  parent: string | null;
  release: string | null;
  tags: string[];
  created: string;
  updated: string;
  /** #138: derived — who last touched the issue (human | synced | ai-proposal). */
  last_touch?: "human" | "synced" | "ai-proposal";
}

interface IssueDetail extends IssueSummary {
  revision: number;
  body: string;
}

interface ReleaseSummary {
  id: string;
  title: string;
  status: string;
  created: string;
  updated: string;
}

interface ReleaseDetail {
  release: ReleaseSummary & { target?: string | null };
  issues: { id: string; title: string; status: string }[];
}

const NEEDS_REVIEW = "needs-review";

/** Stage 3 (#98): pending proposal as served by GET /api/issues/:id/proposals. */
interface PendingProposal {
  proposal_id: string;
  state: string;
  field: string;
  current: string;
  proposed: string;
  rationale: string | null;
  ts: string;
}

/** Agent-stream record as served by GET /api/issues/:id/records. */
interface StreamRecord {
  seq: number;
  ts: string;
  actor: string;
  data: { type?: string; [k: string]: unknown };
}

/** #252: one commit from GET /api/issues/<id>/history (human-side history). */
interface HistoryEntry {
  sha: string;
  ts: string;
  actor: string;
  summary: string;
}

/** #137/#169: whitelisted view of .tissue/config.yml as served by
 * GET /api/config. The agent block never contains key material — only
 * `api_key_ref` (a name); secret-named sub-keys are scrubbed server-side. */
interface ConfigView {
  project?: string;
  remote?: string;
  agent?: {
    mode?: "command" | "http";
    command?: string;
    args?: string[];
    timeout_sec?: number;
    env?: Record<string, string>;
    endpoint?: string;
    model?: string;
    api_key_ref?: string;
  };
  [k: string]: unknown;
}

/** #137: agent-run outcome returned by POST /api/issues/:id/sync. */
interface AgentRunOutcome {
  exit_code: number | null;
  timed_out: boolean;
  duration_ms: number;
  success: boolean;
}

/** #143: product metadata as served by GET /api/meta. */
interface MetaInfo {
  product: string;
  version: string;
  api_version: string;
  license: string;
  license_url?: string;
  build?: { target?: string; profile?: string };
}

interface MeInfo {
  authenticated: boolean;
  accounts_enabled: boolean;
  username?: string;
  csrf_token?: string;
}

/** #135/#175/#178: one entry of GET /api/projects. */
interface ProjectInfo {
  name: string;
  prefix: string;
  default?: boolean;
}

/** #175/#178: the authoritative project list — GET /api/projects (the
 * config mapping), NOT issue-id prefixes: a project with zero issues must
 * still appear in the switcher and on the Projects page. */
async function loadProjects(): Promise<ProjectInfo[]> {
  const data = await fetchJson<{ projects: ProjectInfo[] }>("/api/projects");
  return data.projects ?? [];
}

/** #178: cached project list for forms/selectors, refreshed by loadIssues. */
let cachedProjects: ProjectInfo[] = [];

/** API token, sessionStorage only — never persisted server-side (#98 AC5). */
const TOKEN_KEY = "tissue-api-token";
let csrfToken = "";
let currentUser = "";
let accountsEnabled = false;
let authAllowed = true;

function getToken(): string {
  return sessionStorage.getItem(TOKEN_KEY) ?? "";
}

function setToken(t: string): void {
  if (t) sessionStorage.setItem(TOKEN_KEY, t);
  else sessionStorage.removeItem(TOKEN_KEY);
}

/** App state: the full issue list plus the current view/filters. */
let allIssues: IssueSummary[] = [];

const app = () => {
  const el = document.getElementById("app");
  if (!el) return;
  return el;
};

function esc(s: string): string {
  return s
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function bearerHeaders(): Record<string, string> {
  const token = getToken();
  return token ? { Authorization: `Bearer ${token}` } : {};
}

function csrfHeaders(): Record<string, string> {
  return csrfToken ? { "X-CSRF-Token": csrfToken } : {};
}

function handleAuthResponse(res: Response): void {
  if (res.status !== 401) return;
  currentUser = "";
  csrfToken = "";
  authAllowed = !accountsEnabled || getToken().length > 0;
  renderAuthStatus();
  if (!authAllowed) renderLogin();
}

async function postJson<T>(url: string, body: unknown): Promise<T> {
  const res = await fetch(url, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      ...bearerHeaders(),
      ...csrfHeaders(),
    },
    body: JSON.stringify(body),
  });
  handleAuthResponse(res);
  const data = (await res.json().catch(() => null)) as { error?: string } | null;
  if (!res.ok) {
    throw new Error(data?.error ?? `request failed: ${res.status}`);
  }
  return data as T;
}

/** #137: PUT helper for /api/config (token-protected write). */
async function putJson<T>(url: string, body: unknown): Promise<T> {
  const res = await fetch(url, {
    method: "PUT",
    headers: {
      "Content-Type": "application/json",
      ...bearerHeaders(),
      ...csrfHeaders(),
    },
    body: JSON.stringify(body),
  });
  handleAuthResponse(res);
  const data = (await res.json().catch(() => null)) as { error?: string } | null;
  if (!res.ok) {
    throw new Error(data?.error ?? `request failed: ${res.status}`);
  }
  return data as T;
}

async function fetchJson<T>(url: string): Promise<T> {
  const res = await fetch(url, { method: "GET", headers: bearerHeaders() });
  handleAuthResponse(res);
  if (!res.ok) {
    const data = (await res.json().catch(() => null)) as { error?: string } | null;
    throw new Error(data?.error ?? `request failed: ${res.status}`);
  }
  return (await res.json()) as T;
}

/** #174: GET with the bearer token (the token-management endpoints are
 * authed even for reads — the list is masked, only issue returns a secret). */
async function fetchAuthed<T>(url: string): Promise<T> {
  const res = await fetch(url, {
    method: "GET",
    headers: bearerHeaders(),
  });
  handleAuthResponse(res);
  const data = (await res.json().catch(() => null)) as { error?: string } | null;
  if (!res.ok) {
    throw new Error(data?.error ?? `request failed: ${res.status}`);
  }
  return data as T;
}

/** #174: managed token as served by GET /api/tokens (masked — no hashes,
 * no secrets). */
interface TokenEntryView {
  id: string;
  label: string;
  created: string;
}

/** #211: the workflow statuses and issue types. */
const STATUSES = ["open", "in-progress", "review", "done", "rejected"] as const;
const TYPES = ["feature", "task", "bug"] as const;

function statusClass(status: string): string {
  if (status === "open") return "status-open";
  if (status === "in-progress") return "status-in-progress";
  if (status === "review") return "status-review";
  if (status === "done") return "status-done";
  if (status === "rejected") return "status-rejected";
  return "status-closed"; // legacy/unknown fallback
}

/** #211: type badge shown on every list row. */
function typeBadgeHtml(issue: IssueSummary): string {
  const t = issue.type ?? "task";
  return `<span class="badge type-badge type-${esc(t)}" title="issue type">${esc(t)}</span>`;
}

function badgeHtml(tags: string[]): string {
  return tags.includes(NEEDS_REVIEW)
    ? `<span class="badge-review" title="An agent proposed a change (or a new issue); you approve or reject it. Nothing in the human format changes until you decide.">AWAITING DECISION</span>`
    : "";
}

/** #138: the derived last-touch badge. */
function lastTouchBadge(issue: IssueSummary): string {
  const lt = issue.last_touch ?? "human";
  const label = lt === "synced" ? "synced" : lt === "ai-proposal" ? "AI proposal" : "human";
  return `<span class="last-touch last-touch-${esc(lt)}" title="who last touched this issue">${esc(label)}</span>`;
}

function rowHtml(issue: IssueSummary): string {
  const title = esc(issue.title);
  const updated = esc(new Date(issue.updated).toLocaleString());
  // #250: summary as a muted second line (only when present).
  const summaryLine = issue.summary
    ? `<div class="issue-summary" title="${esc(issue.summary)}">${esc(issue.summary)}</div>`
    : "";
  return `<li class="issue-row">
    <span class="issue-id">${esc(issue.id)}</span>
    <a class="issue-link issue-title" href="#/issue/${encodeURIComponent(issue.id)}">${title}</a>
    ${summaryLine}
    <span class="badge project-badge" title="project (id prefix)">${esc(projectOf(issue.id))}</span>
    ${typeBadgeHtml(issue)}
    <span class="status-dot ${statusClass(issue.status)}" title="status: ${esc(issue.status)}"></span>
    <span class="status ${statusClass(issue.status)}">${esc(issue.status)}</span>
    ${lastTouchBadge(issue)}
    ${badgeHtml(issue.tags)}
    <span class="issue-updated" title="updated">${updated}</span>
  </li>`;
}

function issueNumber(id: string): number {
  const m = /^([A-Z]+)-(\d+)$/.exec(id);
  return m ? parseInt(m[2], 10) : Number.MAX_SAFE_INTEGER;
}

/** Project = issue-ID prefix (e.g. IAM-1 -> IAM). */
function projectOf(id: string): string {
  const m = /^([A-Z]+)-\d+$/.exec(id);
  return m ? m[1] : "";
}

/** Distinct projects present in the loaded issues, sorted. */
function knownProjects(issues: IssueSummary[]): string[] {
  const set = new Set<string>();
  for (const i of issues) {
    const p = projectOf(i.id);
    if (p) set.add(p);
  }
  return [...set].sort();
}

/** #221: the single code path for the project switcher's prefix list — GET
 * /api/projects (the persisted config mapping is authoritative, #175/#178),
 * unioned with issue-derived prefixes so ad-hoc prefixes still filter; if the
 * API read fails, issue-derived prefixes are the fallback — never wiped. */
async function projectPrefixes(issues: IssueSummary[]): Promise<string[]> {
  let prefixes: string[];
  try {
    prefixes = (await loadProjects()).map((p) => p.prefix);
  } catch {
    prefixes = knownProjects(issues);
  }
  return [...new Set([...prefixes, ...knownProjects(issues)])].sort();
}

/** #175/#178/#221: populate the project switcher via projectPrefixes() — a
 * project with no issues yet still shows. */
async function populateProjectSelect(issues: IssueSummary[]): Promise<void> {
  const select = document.getElementById("project-select") as HTMLSelectElement | null;
  if (!select) return;
  const current = select.value;
  const prefixes = await projectPrefixes(issues);
  // Rebuild options: "All projects" + one per prefix.
  select.innerHTML =
    `<option value="">All projects</option>` +
    prefixes.map((p) => `<option value="${esc(p)}">${esc(p)}</option>`).join("");
  // Keep the previous selection if still valid (e.g. hash links).
  if (prefixes.includes(current)) select.value = current;
}

/** #135: "+ New project" — create a project via POST /api/projects
 * (token-protected) and repopulate the switcher. */
function bindNewProject(): void {
  const btn = document.getElementById("new-project-btn");
  const form = document.getElementById("new-project-form");
  if (!btn || !form) return;
  btn.addEventListener("click", () => {
    form.hidden = !form.hidden;
    if (!form.hidden) {
      const name = document.getElementById("new-project-name") as HTMLInputElement | null;
      if (name) name.focus();
    }
  });
  const cancel = document.getElementById("new-project-cancel");
  cancel?.addEventListener("click", () => {
    form.hidden = true;
  });
  // Prefill the prefix uppercase from the name as it is typed.
  const nameEl = document.getElementById("new-project-name") as HTMLInputElement | null;
  const prefixEl = document.getElementById("new-project-prefix") as HTMLInputElement | null;
  nameEl?.addEventListener("input", () => {
    if (prefixEl && nameEl) prefixEl.value = nameEl.value.toUpperCase().replace(/[^A-Z]/g, "");
  });
  const create = document.getElementById("new-project-create");
  const result = document.getElementById("new-project-result");
  create?.addEventListener("click", async () => {
    if (!result || !nameEl || !prefixEl) return;
    const name = nameEl.value.trim();
    const prefix = prefixEl.value.trim();
    if (!name || !prefix) {
      result.textContent = "Both a name and an uppercase prefix are required (e.g. ops + OPS).";
      return;
    }
    if (!/^[A-Z]+$/.test(prefix)) {
      result.textContent = "The prefix must be uppercase ASCII letters (e.g. OPS).";
      return;
    }
    result.textContent = "…";
    try {
      await postJson<{ created: boolean }>("/api/projects", { name, prefix, actor: "human:gui" });
      result.textContent = `Created ${name} (${prefix}).`;
      form.hidden = true;
      nameEl.value = "";
      prefixEl.value = "";
      // #175: repopulate the switcher from GET /api/projects (the persisted
      // config mapping, not issue prefixes) and select the new project.
      await loadIssues();
      const select = document.getElementById("project-select") as HTMLSelectElement | null;
      if (select) select.value = prefix;
      if (select) {
        const opt = Array.from(select.options).find((o) => o.value === prefix);
        if (opt) select.value = prefix;
        else {
          const o = document.createElement("option");
          o.value = prefix;
          o.textContent = prefix;
          select.add(o);
          select.value = prefix;
        }
      }
      // #178: if the Projects page is showing, re-render it with the new row.
      if ((window.location.hash || "").startsWith("#/projects")) await renderProjects();
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      result.textContent = /401|token/i.test(msg)
        ? "Saving failed — set the API token first (it protects all write actions)."
        : msg;
    }
  });
}

function activeProject(): string {
  const select = document.getElementById("project-select") as HTMLSelectElement | null;
  return select ? select.value : "";
}

function activeStatus(): string {
  const m = /[#?]status=([^&]+)/.exec(window.location.hash);
  return m ? decodeURIComponent(m[1]) : "";
}

/** #211: ?type= filter param. */
function activeType(): string {
  const m = /[#?]type=([^&]+)/.exec(window.location.hash);
  return m ? decodeURIComponent(m[1]) : "";
}

function applyFilters(issues: IssueSummary[]): IssueSummary[] {
  const project = activeProject();
  const status = activeStatus();
  const type = activeType();
  let out = issues;
  if (project) out = out.filter((i) => projectOf(i.id) === project);
  if (status) out = out.filter((i) => i.status === status);
  if (type) out = out.filter((i) => (i.type ?? "task") === type);
  return out;
}

function renderRows(issues: IssueSummary[]): void {
  const list = document.getElementById("issue-list");
  if (!list) return;
  const visible = applyFilters(issues);
  list.innerHTML =
    visible.length > 0
      ? visible.map(rowHtml).join("")
      : `<li class="empty-row">No matching issues.</li>`;
}

function searchInputHtml(): string {
  // #212: searches id/title/body/tags/status server-side (GET /api/issues?q=).
  return `<input type="search" id="search" class="search" placeholder="Search id, title, body, tags, status…" aria-label="Search issues">`;
}

/** #211: type/status filter selects for the list toolbar (hash params). */
function filterSelectHtml(): string {
  const status = activeStatus();
  const type = activeType();
  return `<select id="filter-type" class="filter-select" aria-label="Filter by type">
      <option value="">all types</option>
      ${TYPES.map((t) => `<option value="${t}"${t === type ? " selected" : ""}>${t}</option>`).join("")}
    </select>
    <select id="filter-status" class="filter-select" aria-label="Filter by status">
      <option value="">all statuses</option>
      ${STATUSES.map((s) => `<option value="${s}"${s === status ? " selected" : ""}>${s}</option>`).join("")}
    </select>`;
}

/** #211: toolbar filter selects write their hash param and re-route. */
function bindFilters(): void {
  for (const [id, param] of [
    ["filter-type", "type"],
    ["filter-status", "status"],
  ] as const) {
    document.getElementById(id)?.addEventListener("change", (e) => {
      const v = (e.target as HTMLSelectElement).value;
      const hash = window.location.hash || "#/issues";
      const base = hash.split("?")[0] || "#/issues";
      const params = new URLSearchParams(hash.split("?")[1] ?? "");
      if (v) params.set(param, v);
      else params.delete(param);
      const qs = params.toString();
      window.location.hash = qs ? `${base}?${qs}` : base;
    });
  }
}

/** #212: search goes through the API (`?q=`) so body/tags/status are covered
 * by the same matcher as the CLI — not a client-side id/title-only filter. */
function bindSearch(): void {
  const input = document.getElementById("search") as HTMLInputElement | null;
  if (!input) return;
  input.addEventListener("input", () => {
    const q = input.value.trim();
    if (!q) {
      renderRows(allIssues);
      return;
    }
    void (async () => {
      try {
        const data = await fetchJson<{ issues: IssueSummary[] }>(
          `/api/issues?q=${encodeURIComponent(q)}`
        );
        renderRows(data.issues ?? []);
      } catch (e) {
        const list = document.getElementById("issue-list");
        if (list) {
          list.innerHTML = `<li class="empty-row">Search failed: ${esc(e instanceof Error ? e.message : String(e))}</li>`;
        }
      }
    })();
  });
}

/** The issue body template the CLI's `create` uses (#134). */
const CREATE_BODY_TEMPLATE =
  "## Summary\n\nDescribe the issue.\n\n## Acceptance criteria\n\n- [ ] First criterion\n";

/** #134/#172/#176: "+ New issue" form — an explicit project selector
 * (populated from GET /api/projects, defaulting to the current filter or
 * the configured default project); the id prefix is derived from the
 * selected project. There is deliberately NO hardcoded "IAM" fallback:
 * with no projects configured the form shows an error instead. */
function newIssueFormHtml(): string {
  const projects = cachedProjects;
  const current = activeProject();
  const def = projects.find((p) => p.default) ?? projects[0];
  const selected = projects.find((p) => p.prefix === current) ?? def;
  if (!selected) {
    return `<div class="new-issue-form" id="new-issue-form" hidden>
    <h3>New issue</h3>
    <p class="error">No projects configured — create a project first ("+ New project").</p>
    <button id="new-issue-cancel" class="btn btn-ghost">Cancel</button>
  </div>`;
  }
  const prefix = selected.prefix;
  const next = nextIssueNumber(prefix);
  const options = projects
    .map((p) => `<option value="${esc(p.prefix)}"${p.prefix === prefix ? " selected" : ""}>${esc(p.name)} (${esc(p.prefix)})</option>`)
    .join("");
  // #211: type picker + optional parent picker (features among all issues).
  const featureOptions = allIssues
    .filter((i) => (i.type ?? "task") === "feature")
    .map((i) => `<option value="${esc(i.id)}">${esc(i.id)} — ${esc(i.title)}</option>`)
    .join("");
  return `<div class="new-issue-form" id="new-issue-form" hidden>
    <h3>New issue</h3>
    <label>Project
      <select id="new-issue-project" aria-label="Project">${options}</select>
    </label>
    <label>Id
      <input id="new-issue-id" type="text" value="${esc(prefix + "-" + next)}"
             aria-label="Issue id (PREFIX-number)">
    </label>
    <label>Type
      <select id="new-issue-type" aria-label="Issue type">
        ${TYPES.map((t) => `<option value="${t}"${t === "task" ? " selected" : ""}>${t}</option>`).join("")}
      </select>
    </label>
    <label>Parent feature (optional — task/bug only)
      <select id="new-issue-parent" aria-label="Parent feature">
        <option value="">(none)</option>${featureOptions}
      </select>
    </label>
    <label>Title
      <input id="new-issue-title" type="text" placeholder="One line" aria-label="Issue title">
    </label>
    <label>Body
      <textarea id="new-issue-body" rows="8" aria-label="Issue body">${esc(CREATE_BODY_TEMPLATE)}</textarea>
    </label>
    <button id="new-issue-create" class="btn btn-primary">Create issue</button>
    <button id="new-issue-cancel" class="btn btn-ghost">Cancel</button>
    <p id="new-issue-result" class="edit-result" aria-live="polite"></p>
  </div>`;
}

/** Next free number under a prefix, from the loaded issues. */
function nextIssueNumber(prefix: string): number {
  let max = 0;
  for (const i of allIssues) {
    const m = new RegExp(`^${prefix}-(\\d+)$`).exec(i.id);
    if (m) max = Math.max(max, parseInt(m[1], 10));
  }
  return max + 1;
}

function bindNewIssue(): void {
  const form = document.getElementById("new-issue-form");
  if (!form) return;
  const result = document.getElementById("new-issue-result");
  const idEl = document.getElementById("new-issue-id") as HTMLInputElement | null;
  const projectEl = document.getElementById("new-issue-project") as HTMLSelectElement | null;
  const typeEl = document.getElementById("new-issue-type") as HTMLSelectElement | null;
  const parentEl = document.getElementById("new-issue-parent") as HTMLSelectElement | null;
  const titleEl = document.getElementById("new-issue-title") as HTMLInputElement | null;
  const bodyEl = document.getElementById("new-issue-body") as HTMLTextAreaElement | null;
  document.getElementById("new-issue-cancel")?.addEventListener("click", () => {
    form.hidden = true;
  });
  // #172/#176: changing the project re-derives the id prefix — no silent
  // fallback to another project's prefix.
  projectEl?.addEventListener("change", () => {
    if (idEl && projectEl) {
      idEl.value = `${projectEl.value}-${nextIssueNumber(projectEl.value)}`;
    }
  });
  document.getElementById("new-issue-create")?.addEventListener("click", async () => {
    if (!result || !idEl || !titleEl) return;
    const id = idEl.value.trim();
    const title = titleEl.value.trim();
    const projectPrefix = projectEl ? projectEl.value : "";
    if (!/^[A-Z]+-\d+$/.test(id)) {
      result.textContent = "The id must look like PREFIX-number (e.g. IAM-6).";
      return;
    }
    // #176: the id prefix must match the selected project — mismatch is an
    // inline error, never a silent re-prefixing.
    if (projectPrefix && !id.startsWith(`${projectPrefix}-`)) {
      result.textContent = `Id ${id} does not match the selected project's prefix ${projectPrefix} — use ${projectPrefix}-<number>.`;
      return;
    }
    if (!title) {
      result.textContent = "A one-line title is required.";
      return;
    }
    result.textContent = "…";
    try {
      const selected = cachedProjects.find((p) => p.prefix === projectPrefix);
      // #211: type + parent flow through create; a feature has no parent.
      const itype = typeEl ? typeEl.value : "task";
      const parent = itype === "feature" ? undefined : parentEl?.value || undefined;
      await postJson<{ created: string }>("/api/issues", {
        id,
        title,
        body: bodyEl ? bodyEl.value : undefined,
        actor: "human:gui",
        project: selected?.name,
        type: itype,
        parent,
      });
      // Created: navigate to the new issue's detail.
      window.location.hash = `#/issue/${encodeURIComponent(id)}`;
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      result.textContent = /401|token/i.test(msg)
        ? "Creating failed — set the API token first (it protects all write actions)."
        : /already exists/i.test(msg)
          ? `Issue ${id} already exists — pick another number.`
          : msg;
    }
  });
}

function renderIssueList(): void {
  const el = app();
  if (!el) return;
  const visible = applyFilters(allIssues);
  // #134: the token bar lives on the list header so every write action
  // (new issue, approve/reject, sync, edit) shares one token entry point.
  const header = `
    ${tokenBarHtml()}
    <div class="list-toolbar">
      ${searchInputHtml()}
      ${filterSelectHtml()}
      <button id="new-issue-btn" class="btn" title="Create an issue (needs the API token)">+ New issue</button>
    </div>
    ${newIssueFormHtml()}`;
  bindTokenBar();
  if (visible.length === 0) {
    el.innerHTML = `
    ${header}
    <p class="placeholder">No issues yet — create the first one with the “+ New issue” button above.</p>`;
    document.getElementById("new-issue-btn")?.addEventListener("click", () => {
      const f = document.getElementById("new-issue-form");
      if (f) f.hidden = !f.hidden;
    });
    bindNewIssue();
    bindSearch();
    bindFilters();
    return;
  }
  el.innerHTML = `
    ${header}
    <ul class="issue-list" id="issue-list">${visible.map(rowHtml).join("")}</ul>`;
  document.getElementById("new-issue-btn")?.addEventListener("click", () => {
    const f = document.getElementById("new-issue-form");
    if (f) f.hidden = !f.hidden;
    if (!f?.hidden) {
      const t = document.getElementById("new-issue-title") as HTMLInputElement | null;
      t?.focus();
    }
  });
  bindNewIssue();
  bindSearch();
  bindFilters();
}

interface ProposalForQueue {
  issue: IssueSummary;
  proposal: PendingProposal;
}

/** #199: outside Settings and the login screen, never render a token input —
 *  browsers/password managers autofill password fields, leaking the token onto
 *  every view. Masked status chip with Change (→ Settings) / Clear instead. */
function tokenBarHtml(): string {
  const has = !!getToken();
  return `<div class="token-bar">
    ${has
      ? `<span class="token-hint">API token set (this browser session only)</span>
         <a class="btn btn-ghost" id="token-change" href="#/settings">Change</a>
         <button id="token-clear" class="btn btn-ghost">Clear</button>`
      : `<span class="token-hint">No API token — writes are read-only. <a id="token-change" href="#/settings">Set it on Settings</a></span>`}
  </div>`;
}

/** #199: the token entry field exists only on Settings and the login screen,
 *  hardened against autofill (autocomplete="new-password", dedicated name). */
function settingsTokenBarHtml(): string {
  const has = !!getToken();
  return `<div class="token-bar">
    <input type="password" id="api-token" name="tissue-api-token-entry" class="token-input"
      placeholder="API token (sessionStorage only)" aria-label="API token"
      autocomplete="new-password">
    <button id="token-save" class="btn btn-primary">${has ? "Update token" : "Save token"}</button>
    ${has ? `<button id="token-clear" class="btn btn-ghost">Clear</button>` : ""}
    <span class="token-hint">stored in this browser session only — never sent to disk</span>
  </div>`;
}

function bindTokenBar(): void {
  const save = document.getElementById("token-save");
  const input = document.getElementById("api-token") as HTMLInputElement | null;
  if (save && input) {
    save.addEventListener("click", () => {
      setToken(input.value.trim());
      input.value = ""; // #199: never leave the token in the field
      void routeWithAuth();
    });
  }
  const clear = document.getElementById("token-clear");
  if (clear) {
    clear.addEventListener("click", () => {
      setToken("");
      void routeWithAuth();
    });
  }
}

function proposalCardHtml(entry: ProposalForQueue): string {
  const p = entry.proposal;
  return `<li class="proposal-card" id="proposal-${esc(p.proposal_id)}">
    <div class="proposal-head">
      <a class="issue-link issue-id" href="#/issue/${encodeURIComponent(entry.issue.id)}">${esc(entry.issue.id)}</a>
      <span class="proposal-id">${esc(p.proposal_id)}</span>
      <span class="proposal-field">field: <code>${esc(p.field)}</code></span>
    </div>
    <div class="proposal-diff">
      <div class="diff-row"><span class="diff-label">current</span> <code>${esc(p.current)}</code></div>
      <div class="diff-row"><span class="diff-label">proposed</span> <code class="proposed">${esc(p.proposed)}</code></div>
    </div>
    ${p.rationale ? `<p class="proposal-rationale">${esc(p.rationale)}</p>` : ""}
    <div class="proposal-actions">
      <button class="btn btn-approve" data-issue="${esc(entry.issue.id)}"
        data-proposal="${esc(p.proposal_id)}"
        title="Apply this proposed change to issue.md now (committed; clears awaiting-decision)">Approve</button>
      <button class="btn btn-reject" data-issue="${esc(entry.issue.id)}"
        data-proposal="${esc(p.proposal_id)}"
        title="Decline it: issue.md stays unchanged; your reason is recorded in agent.jsonl so the agent can learn from it">Reject…</button>
      <span class="proposal-result" data-result-for="${esc(p.proposal_id)}"></span>
    </div>
    <p class="proposal-explain">
      <span><strong>Approve</strong> — apply this proposed change to <code>issue.md</code> now (committed; clears awaiting-decision).</span>
      <span><strong>Reject</strong> — decline it: <code>issue.md</code> stays unchanged; your reason is recorded in <code>agent.jsonl</code> so the agent can learn from it.</span>
    </p>
  </li>`;
}

async function decideFromGui(
  issueId: string,
  proposalId: string,
  decision: "approve" | "reject"
): Promise<void> {
  const resultEl = document.querySelector(
    `[data-result-for="${CSS.escape(proposalId)}"]`
  );
  const reason =
    decision === "reject"
      ? window.prompt(`Reason for rejecting ${proposalId} (required — rejections are data):`) ?? ""
      : undefined;
  if (decision === "reject" && !reason) {
    if (resultEl) resultEl.textContent = "rejection requires a reason";
    return;
  }
  try {
    const res = await postJson<{ decision: string; commit: string }>(
      `/api/issues/${encodeURIComponent(issueId)}/${decision}`,
      {
        proposal_id: proposalId,
        ...(reason !== undefined ? { reason } : {}),
        actor: "human:gui",
      }
    );
    if (resultEl) {
      resultEl.textContent = `${res.decision} (${res.commit.slice(0, 7)}) — refreshing…`;
    }
    await loadIssues();
    await route();
  } catch (e) {
    if (resultEl) {
      resultEl.textContent = e instanceof Error ? e.message : String(e);
    }
  }
}

function bindProposalActions(): void {
  document.querySelectorAll<HTMLButtonElement>(".btn-approve").forEach((b) => {
    b.addEventListener("click", () => {
      const issue = b.dataset.issue ?? "";
      const proposal = b.dataset.proposal ?? "";
      void decideFromGui(issue, proposal, "approve");
    });
  });
  document.querySelectorAll<HTMLButtonElement>(".btn-reject").forEach((b) => {
    b.addEventListener("click", () => {
      const issue = b.dataset.issue ?? "";
      const proposal = b.dataset.proposal ?? "";
      void decideFromGui(issue, proposal, "reject");
    });
  });
}

async function renderReviewQueue(): Promise<void> {
  const el = app();
  if (!el) return;
  const flagged = allIssues.filter((i) => i.tags.includes(NEEDS_REVIEW));
  el.innerHTML = `
    <h2 class="view-title">Awaiting your decision</h2>
    <p class="settings-note">AI proposals awaiting your decision — nothing changes in the
      human format until you approve.</p>
    ${tokenBarHtml()}`;
  bindTokenBar();
  if (flagged.length === 0) {
    el.insertAdjacentHTML(
      "beforeend",
      `<p class="placeholder">Nothing awaiting your decision yet. Proposals (stored
      tag <code>needs-review</code>) appear here.</p>`
    );
    return;
  }
  const entries: ProposalForQueue[] = [];
  for (const issue of flagged) {
    try {
      const proposals = await fetchJson<PendingProposal[]>(
        `/api/issues/${encodeURIComponent(issue.id)}/proposals`
      );
      for (const p of proposals) entries.push({ issue, proposal: p });
    } catch {
      // unreadable stream: the badge still shows in the issue list
    }
  }
  if (entries.length === 0) {
    el.insertAdjacentHTML(
      "beforeend",
      `<p class="placeholder">${flagged.length} issue(s) awaiting your decision but no
      pending proposals could be read.</p>`
    );
    return;
  }
  el.insertAdjacentHTML(
    "beforeend",
    `<ul class="proposal-list">${entries.map(proposalCardHtml).join("")}</ul>`
  );
  bindProposalActions();
}

/** #173: "+ New release" form — POST /api/releases with the token, then
 * navigate to the created release. */
function newReleaseFormHtml(): string {
  return `<div class="new-issue-form" id="new-release-form" hidden>
    <h3>New release</h3>
    <label>Id
      <input id="new-release-id" type="text" placeholder="v1.2.3" aria-label="Release id (v + semver)">
    </label>
    <label>Title
      <input id="new-release-title" type="text" placeholder="One line" aria-label="Release title">
    </label>
    <button id="new-release-create" class="btn">Create release</button>
    <button id="new-release-cancel" class="btn btn-ghost">Cancel</button>
    <p id="new-release-result" class="edit-result" aria-live="polite"></p>
  </div>`;
}

function bindNewRelease(): void {
  const form = document.getElementById("new-release-form");
  if (!form) return;
  const result = document.getElementById("new-release-result");
  const idEl = document.getElementById("new-release-id") as HTMLInputElement | null;
  const titleEl = document.getElementById("new-release-title") as HTMLInputElement | null;
  document.getElementById("new-release-cancel")?.addEventListener("click", () => {
    form.hidden = true;
  });
  document.getElementById("new-release-create")?.addEventListener("click", async () => {
    if (!result || !idEl || !titleEl) return;
    const id = idEl.value.trim();
    const title = titleEl.value.trim();
    if (!/^v\d+\.\d+\.\d+$/.test(id)) {
      result.textContent = "The id must be v + semver (e.g. v1.2.3).";
      return;
    }
    if (!title) {
      result.textContent = "A one-line title is required.";
      return;
    }
    result.textContent = "…";
    try {
      await postJson<{ created: string }>("/api/releases", { id, title, actor: "human:gui" });
      window.location.hash = `#/releases/${encodeURIComponent(id)}`;
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      result.textContent = /401|token/i.test(msg)
        ? "Creating failed — set the API token first (it protects all write actions)."
        : /already exists|409/i.test(msg)
          ? `Release ${id} already exists — pick another version.`
          : msg;
    }
  });
}

/** #178: the Projects page — every configured project with prefix,
 * default marker, issue counts (derived client-side from GET /api/issues),
 * a per-project link, and the "+ New project" create form (POST
 * /api/projects, fixed in #175). */
async function renderProjects(): Promise<void> {
  const el = app();
  if (!el) return;
  try {
    const projects = await loadProjects();
    // #201: counts per prefix from a fresh UNFILTERED /api/issues (existing
    // endpoints only) — the global allIssues can be filtered/stale when a
    // project is active, which made other projects show 0.
    const fresh = await fetchJson<{ issues: IssueSummary[] }>("/api/issues").catch(() => null);
    const countSource = fresh ? fresh.issues : allIssues;
    const counts = new Map<string, { open: number; review: number; total: number }>();
    for (const i of countSource) {
      const p = projectOf(i.id);
      const c = counts.get(p) ?? { open: 0, review: 0, total: 0 };
      c.total += 1;
      // #211: open/in-progress/review all count as active work.
      if (i.status === "open" || i.status === "in-progress" || i.status === "review") c.open += 1;
      if (i.tags.includes("needs-review")) c.review += 1;
      counts.set(p, c);
    }
    if (projects.length === 0) {
      el.innerHTML = `
        <h2>Projects</h2>
        <p class="loading">No projects configured yet — issues need a project (#176). Create the first one:</p>
        ${newProjectFormHtml()}
        ${tokenBarHtml()}`;
      bindTokenBar();
      bindNewProject();
      return;
    }
    const rows = projects
      .map((p) => {
        const c = counts.get(p.prefix) ?? { open: 0, review: 0, total: 0 };
        return `<li class="issue-row project-row">
          <a class="issue-link issue-title" href="#/issues?project=${esc(encodeURIComponent(p.prefix))}">${esc(p.name)}</a>
          <span class="badge project-badge">${esc(p.prefix)}</span>
          ${p.default ? '<span class="badge">default</span>' : ""}
          <span class="hint">${c.total} issue(s) · ${c.open} open · ${c.review} awaiting decision</span>
        </li>`;
      })
      .join("");
    el.innerHTML = `
      <div class="list-toolbar">
        <h2>Projects</h2>
        <button id="new-project-btn" class="btn" title="Create a project (needs the API token)">+ New project</button>
      </div>
      ${newProjectFormHtml()}
      <ul class="issue-list">${rows}</ul>
      ${tokenBarHtml()}`;
    bindTokenBar();
    bindNewProject();
    // #201: row navigation is the anchor's #/issues?project=<prefix> href;
    // route() applies the param to the switcher.
  } catch (e) {
    el.innerHTML = `<p class="error">${esc(e instanceof Error ? e.message : String(e))}</p>`;
  }
}

/** #178: the "+ New project" create form (moved from the sidebar to the
 * Projects page; #175/#166 semantics unchanged). */
function newProjectFormHtml(): string {
  return `<div id="new-project-form" class="new-project-form" hidden>
    <input id="new-project-name" type="text" placeholder="name (e.g. ops)" aria-label="Project name">
    <input id="new-project-prefix" type="text" placeholder="prefix (e.g. OPS)" aria-label="Issue-id prefix">
    <button id="new-project-create" class="btn btn-primary">Create</button>
    <button id="new-project-cancel" class="btn btn-ghost">Cancel</button>
    <p id="new-project-result" class="edit-result" aria-live="polite"></p>
  </div>`;
}

async function renderReleases(): Promise<void> {
  const el = app();
  if (!el) return;
  try {
    const releases = await fetchJson<ReleaseSummary[]>("/api/releases");
    // #206: never early-return on empty — the toolbar + create form must
    // render so the first release can be created from the GUI.
    const rows = releases
      .slice()
      .sort((a, b) => b.id.localeCompare(a.id))
      .map((r) => {
        const cls = r.status === "cut" ? "status-closed" : "status-open";
        return `<li class="issue-row">
        <span class="issue-id">${esc(r.id)}</span>
        <a class="issue-link issue-title" href="#/releases/${encodeURIComponent(r.id)}">${esc(r.title)}</a>
        <span class="status ${cls}">${esc(r.status)}</span>
        <span class="issue-updated" title="updated">${esc(new Date(r.updated).toLocaleString())}</span>
      </li>`;
      })
      .join("");
    el.innerHTML = `
      ${tokenBarHtml()}
      <div class="list-toolbar">
        <button id="new-release-btn" class="btn" title="Create a release (needs the API token)">+ New release</button>
      </div>
      ${newReleaseFormHtml()}
      ${
        releases.length === 0
          ? `<p class="loading">No releases in this issue repo yet.</p>`
          : `<ul class="issue-list">${rows}</ul>`
      }`;
    bindTokenBar();
    document.getElementById("new-release-btn")?.addEventListener("click", () => {
      const f = document.getElementById("new-release-form");
      if (f) f.hidden = !f.hidden;
      if (!f?.hidden) {
        const t = document.getElementById("new-release-id") as HTMLInputElement | null;
        t?.focus();
      }
    });
    bindNewRelease();
  } catch (e) {
    el.innerHTML = `<p class="error">${esc(e instanceof Error ? e.message : String(e))}</p>`;
  }
}

async function renderReleaseDetail(id: string): Promise<void> {
  const el = app();
  if (!el) return;
  try {
    const data = await fetchJson<ReleaseDetail>(
      `/api/releases/${encodeURIComponent(id)}`
    );
    const r = data.release;
    const cls = r.status === "cut" ? "status-closed" : "status-open";
    const fm = [
      ["id", esc(r.id)],
      ["status", `<span class="status ${cls}">${esc(r.status)}</span>`],
      ["target", esc(r.target ?? "—")],
      ["created", esc(r.created)],
      ["updated", esc(r.updated)],
    ]
      .map(([k, v]) => `<dt>${k}</dt><dd>${v}</dd>`)
      .join("");
    const issues = data.issues.length
      ? data.issues
          .map(
            (i) => `<li>
            <span class="issue-id">${esc(i.id)}</span>
            <a class="issue-link issue-title" href="#/${encodeURIComponent(i.id)}">${esc(i.title)}</a>
            <span class="status ${statusClass(i.status)}">${esc(i.status)}</span>
          </li>`
          )
          .join("")
      : `<li class="loading">(none assigned)</li>`;
    el.innerHTML = `
      <a class="back-link" href="#/releases">&larr; All releases</a>
      <article class="detail">
        <h2>${esc(r.id)} — ${esc(r.title)}</h2>
        <dl class="front-matter">${fm}</dl>
        <h3>Assigned issues</h3>
        <ul class="issue-list">${issues}</ul>
      </article>`;
  } catch (e) {
    el.innerHTML = `<p class="error">${esc(e instanceof Error ? e.message : String(e))}</p>`;
  }
}

/** #137: the Settings view — whitelisted config (agent block, project,
 * remote) with token-authed editing via PUT /api/config. `api_token` is
 * never fetched, displayed, or accepted by the API. */
/** #137/#169: the Settings view — whitelisted config with a mode-aware
 * agent form (local command or HTTP endpoint). `api_token` and agent key
 * material are never fetched, displayed, or accepted by the API: the key
 * field is write-only and only ever used to print a one-time hint for
 * `.tissue/secrets.yml` / env — the API stores just the `api_key_ref`. */
async function renderSettings(): Promise<void> {
  const el = app();
  if (!el) return;
  el.innerHTML = `
    <h2 class="view-title">Settings</h2>
    <section class="settings-section" id="section-agent">
      <h2>Agent connection</h2>
      <p class="settings-note">Non-secret parts of <code>.tissue/config.yml</code>, saved
        via the write API and committed. The API token is never shown or accepted here —
        manage it in the API tokens section below.</p>
      <details class="settings-note agent-note">
        <summary>Point tissue at a hosted agent (example: Mistral)</summary>
        <pre class="cfg-view">agent:
  mode: http
  endpoint: http://127.0.0.1:8443/v1/chat/completions  # local TLS proxy → https://api.mistral.ai
  model: mistral-small-latest
  api_key_ref: mistral   # key lives in .tissue/secrets.yml or TISSUE_AGENT_API_KEY — never in config.yml
  timeout_sec: 60</pre>
        <p>The agent receives a JSON envelope (#137: issue, revision, field diff,
          stream tail) and returns a proposal or decision. Validate the setup with
          the <strong>Test connection</strong> button below.</p>
        <p><strong>Transport:</strong> this build ships no TLS — <code>https://</code>
          endpoints are refused at run time (<code>unsupported-transport</code>). Put a
          TLS-terminating proxy in front of the hosted API (forwarding to
          <code>https://api.mistral.ai</code>) and point <code>endpoint</code> at the
          proxy's <code>http://</code> address.</p>
      </details>
      <div class="settings-row">
        <label for="cfg-agent-mode">Agent mode</label>
        <select id="cfg-agent-mode" aria-label="Agent mode">
          <option value="none">None (sync stays record-only)</option>
          <option value="command">Local command</option>
          <option value="http">HTTP endpoint</option>
        </select>
      </div>
      <div id="cfg-mode-command">
        <div class="settings-row">
          <label for="cfg-agent-command">Agent command</label>
          <input id="cfg-agent-command" type="text" placeholder="e.g. claude">
        </div>
        <div class="settings-row">
          <label for="cfg-agent-args">Agent args (one per line; <code>{issue}</code> is replaced with the issue id)</label>
          <textarea id="cfg-agent-args" rows="3"></textarea>
        </div>
      </div>
      <div id="cfg-mode-http" hidden>
        <div class="settings-row">
          <label for="cfg-agent-endpoint">Endpoint URL</label>
          <input id="cfg-agent-endpoint" type="text" placeholder="e.g. http://127.0.0.1:8080/v1/chat/completions">
        </div>
        <div class="settings-row">
          <label for="cfg-agent-model">Model</label>
          <input id="cfg-agent-model" type="text" placeholder="e.g. mistral-large-latest">
        </div>
        <div class="settings-row">
          <label for="cfg-agent-keyref">API key reference (<code>api_key_ref</code> — a name, never the key)</label>
          <input id="cfg-agent-keyref" type="text" placeholder="e.g. mistral  or  env:TISSUE_AGENT_API_KEY">
        </div>
        <div class="settings-row">
          <label for="cfg-agent-key">API key (write-only — never stored in config or sent to the API)</label>
          <span class="key-field">
            <input id="cfg-agent-key" type="password" autocomplete="off" placeholder="only needed once, to fill secrets.yml">
            <button id="cfg-agent-key-toggle" type="button" class="btn btn-ghost">Show</button>
          </span>
        </div>
      </div>
      <div class="settings-row">
        <label for="cfg-agent-timeout">Agent timeout (seconds)</label>
        <input id="cfg-agent-timeout" type="number" min="1" step="1">
      </div>
      <div class="settings-row">
        <label for="cfg-remote">Remote</label>
        <input id="cfg-remote" type="text" placeholder="e.g. /srv/tissue-remote (empty = none)">
      </div>
      <div class="settings-actions">
        <div class="settings-actions-row">
          <button id="agent-test-btn" class="btn" type="button" title="Probe the configured agent (POST /api/agent/test)">Test connection</button>
          <p id="agent-test-result" class="edit-result" aria-live="polite"></p>
        </div>
        <div class="settings-actions-row">
          <button id="cfg-save" class="btn btn-primary">Save settings</button>
          <p id="cfg-result" class="edit-result" aria-live="polite"></p>
        </div>
      </div>
      <details class="settings-config-dump">
        <summary>Current config (whitelisted)</summary>
        <pre id="cfg-view" class="cfg-view">loading…</pre>
      </details>
    </section>
    <section class="settings-section" id="section-tokens">
      <h2>API tokens</h2>
      ${settingsTokenBarHtml()}
      <p class="settings-note">The token value is shown <strong>only once</strong>, right
        after issue — copy it then. The list shows id/label/created, never the secret.
        Managing tokens needs the API token itself (the field above).</p>
      <div id="tokens-list" class="tokens-list">loading…</div>
      <div class="settings-row">
        <label for="token-label">New token label</label>
        <input id="token-label" type="text" placeholder="e.g. human:tuomas or agent:dev-1" aria-label="New token label">
      </div>
      <div class="settings-actions">
        <div class="settings-actions-row">
          <button id="token-issue" class="btn">Issue token</button>
          <p id="token-result" class="edit-result" aria-live="polite"></p>
        </div>
        <div id="token-once" class="token-once" hidden>
          <p>New token — shown once, never again:</p>
          <span class="key-field">
            <input id="token-secret" type="text" readonly aria-label="New token value (shown once)">
            <button id="token-copy" type="button" class="btn btn-ghost">Copy</button>
          </span>
        </div>
      </div>
    </section>
    <section class="settings-section" id="section-about">
      <h2>About</h2>
      <div id="about-meta">loading…</div>
    </section>`;
  bindTokenBar();
  let cfg: ConfigView = {};
  try {
    cfg = await fetchJson<ConfigView>("/api/config");
  } catch (e) {
    document.getElementById("cfg-view")!.textContent = String(e instanceof Error ? e.message : e);
  }
  const agent = cfg.agent;
  const mode =
    agent?.mode ?? (agent?.command ? "command" : "none");
  (document.getElementById("cfg-agent-mode") as HTMLSelectElement).value = mode;
  (document.getElementById("cfg-agent-command") as HTMLInputElement).value = agent?.command ?? "";
  (document.getElementById("cfg-agent-args") as HTMLTextAreaElement).value =
    (agent?.args ?? []).join("\n");
  (document.getElementById("cfg-agent-endpoint") as HTMLInputElement).value = agent?.endpoint ?? "";
  (document.getElementById("cfg-agent-model") as HTMLInputElement).value = agent?.model ?? "";
  (document.getElementById("cfg-agent-keyref") as HTMLInputElement).value = agent?.api_key_ref ?? "";
  (document.getElementById("cfg-agent-timeout") as HTMLInputElement).value =
    String(agent?.timeout_sec ?? 120);
  (document.getElementById("cfg-remote") as HTMLInputElement).value = cfg.remote ?? "";
  document.getElementById("cfg-view")!.textContent = JSON.stringify(cfg, null, 2);
  // #200: About section — product metadata from /api/meta (#143).
  const about = document.getElementById("about-meta");
  if (about) {
    try {
      const meta = await fetchJson<MetaInfo>("/api/meta");
      const lic = meta.license_url
        ? `<a href="${esc(meta.license_url)}" rel="noopener noreferrer" target="_blank">${esc(meta.license)}</a>`
        : esc(meta.license);
      about.innerHTML = `<dl class="front-matter">
        <dt>Product</dt><dd>${esc(meta.product)} v${esc(meta.version)}</dd>
        <dt>API</dt><dd>${esc(meta.api_version)}</dd>
        <dt>License</dt><dd>${lic}</dd>
        <dt>Build</dt><dd>${esc(meta.build?.target ?? "?")} (${esc(meta.build?.profile ?? "release")})</dd>
        <dt>Docs</dt><dd><a href="https://github.com/huukit/tissue/tree/main/docs" rel="noopener noreferrer" target="_blank">docs/</a>
          · <a href="https://github.com/huukit/tissue" rel="noopener noreferrer" target="_blank">github.com/huukit/tissue</a></dd>
      </dl>`;
    } catch {
      about.textContent = "metadata unavailable";
    }
  }

  const syncModeSections = () => {
    const m = (document.getElementById("cfg-agent-mode") as HTMLSelectElement).value;
    const cmd = document.getElementById("cfg-mode-command");
    const http = document.getElementById("cfg-mode-http");
    if (cmd) cmd.hidden = m !== "command";
    if (http) http.hidden = m !== "http";
  };
  syncModeSections();
  document.getElementById("cfg-agent-mode")?.addEventListener("change", syncModeSections);
  // #189: "Test connection" probes the configured agent via POST /api/agent/test.
  document.getElementById("agent-test-btn")?.addEventListener("click", async () => {
    const result = document.getElementById("agent-test-result");
    if (!result) return;
    result.textContent = "Testing…";
    result.className = "edit-result";
    try {
      const r = await postJson<{ ok: boolean; mode?: string; detail?: string; latency_ms?: number; error?: string }>(
        "/api/agent/test",
        {}
      );
      if (r.ok) {
        result.textContent = `OK (${r.mode ?? "?"}) — ${r.detail ?? ""} in ${r.latency_ms ?? "?"} ms`;
        result.classList.add("ok");
      } else {
        result.textContent = `Failed (${r.mode ?? "?"}) — ${r.detail ?? ""}${r.error ? `: ${r.error}` : ""}`;
        result.classList.add("error-text");
      }
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      result.textContent = /401|token/i.test(msg)
        ? "Testing failed — set the API token first (write actions need it)."
        : `Testing failed: ${msg}`;
      result.classList.add("error-text");
    }
  });
  const keyInput = document.getElementById("cfg-agent-key") as HTMLInputElement | null;
  document.getElementById("cfg-agent-key-toggle")?.addEventListener("click", (ev) => {
    if (!keyInput) return;
    const show = keyInput.type === "password";
    keyInput.type = show ? "text" : "password";
    (ev.target as HTMLButtonElement).textContent = show ? "Hide" : "Show";
  });

  document.getElementById("cfg-save")?.addEventListener("click", async () => {
    const result = document.getElementById("cfg-result");
    if (!result) return;
    const mode = (document.getElementById("cfg-agent-mode") as HTMLSelectElement).value;
    const timeoutRaw = (document.getElementById("cfg-agent-timeout") as HTMLInputElement).value.trim();
    const timeout = timeoutRaw ? parseInt(timeoutRaw, 10) : NaN;
    if (timeoutRaw && (!Number.isFinite(timeout) || timeout < 1)) {
      result.textContent = "Timeout must be a positive number of seconds.";
      return;
    }
    const timeoutSec = timeoutRaw ? timeout : 120;
    const remote = (document.getElementById("cfg-remote") as HTMLInputElement).value.trim();
    let agentUpdate: Record<string, unknown> | null = null;
    if (mode === "command") {
      const command = (document.getElementById("cfg-agent-command") as HTMLInputElement).value.trim();
      if (!command) {
        result.textContent = "Command mode needs a command (or switch mode to None).";
        return;
      }
      const args = (document.getElementById("cfg-agent-args") as HTMLTextAreaElement).value
        .split("\n")
        .map((s) => s.trim())
        .filter((s) => s.length > 0);
      agentUpdate = { mode: "command", command, args, timeout_sec: timeoutSec };
    } else if (mode === "http") {
      const endpoint = (document.getElementById("cfg-agent-endpoint") as HTMLInputElement).value.trim();
      const keyRef = (document.getElementById("cfg-agent-keyref") as HTMLInputElement).value.trim();
      const model = (document.getElementById("cfg-agent-model") as HTMLInputElement).value.trim();
      if (!/^https?:\/\/\S+$/.test(endpoint)) {
        result.textContent = "Endpoint must be an http(s) URL (e.g. http://127.0.0.1:8080/v1/chat/completions).";
        return;
      }
      if (!keyRef || /\s/.test(keyRef)) {
        result.textContent = "API key reference is required and must be a single token (a secrets.yml name or env:VAR).";
        return;
      }
      agentUpdate = { mode: "http", endpoint, model: model || null, api_key_ref: keyRef, timeout_sec: timeoutSec };
    }
    const update: Record<string, unknown> = { remote, agent: agentUpdate, actor: "human:gui" };
    result.textContent = "…";
    try {
      await putJson<{ updated: boolean }>("/api/config", update);
      // The key field is write-only: if a key was entered, show the one-time
      // instruction for storing it outside git — the API never saw it.
      const keyVal = keyInput?.value.trim() ?? "";
      if (mode === "http" && keyVal && agentUpdate) {
        const ref = (agentUpdate as Record<string, unknown>).api_key_ref as string;
        result.textContent =
          `Saved — config updated and committed. Store the API key once, outside git: ` +
          `add \`${esc(ref)}: "…"\` to <code>.tissue/secrets.yml</code> (gitignored), or export it as <code>TISSUE_AGENT_API_KEY</code>.`;
      } else {
        result.textContent = "Saved — config updated and committed.";
      }
      await renderSettings();
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      result.textContent = /401|token/i.test(msg)
        ? "Saving failed — set the API token first (it protects all write actions)."
        : msg;
    }
  });

  await renderTokensSection();
  document.getElementById("token-issue")?.addEventListener("click", async () => {
    const result = document.getElementById("token-result");
    const labelEl = document.getElementById("token-label") as HTMLInputElement | null;
    if (!result || !labelEl) return;
    const label = labelEl.value.trim();
    if (!label || /\s/.test(label)) {
      result.textContent = "Label is required and must be a single token (e.g. human:tuomas).";
      return;
    }
    result.textContent = "…";
    try {
      const r = await postJson<{ id: string; label: string; secret: string }>("/api/tokens", {
        label,
        actor: "human:gui",
      });
      const once = document.getElementById("token-once");
      const secretEl = document.getElementById("token-secret") as HTMLInputElement | null;
      if (once && secretEl) {
        once.hidden = false;
        secretEl.value = r.secret;
        secretEl.focus();
        secretEl.select();
      }
      result.textContent = `Issued ${r.id} (${r.label}) — copy the value now; it is shown only here.`;
      labelEl.value = "";
      await renderTokensSection();
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      result.textContent = /401|token/i.test(msg)
        ? "Issuing failed — set the API token first (the token API is itself token-protected)."
        : msg;
    }
  });
  document.getElementById("token-copy")?.addEventListener("click", () => {
    const secretEl = document.getElementById("token-secret") as HTMLInputElement | null;
    if (!secretEl) return;
    secretEl.select();
    const done = () => {
      const r = document.getElementById("token-result");
      if (r) r.textContent = "Copied to clipboard.";
    };
    if (navigator.clipboard?.writeText) {
      navigator.clipboard.writeText(secretEl.value).then(done, () => {
        document.execCommand("copy");
        done();
      });
    } else {
      document.execCommand("copy");
      done();
    }
  });
}

/** #174: render the masked token list into the Settings page and bind the
 * per-row Revoke buttons. Needs the bearer token; without it the section
 * shows a hint instead of leaking anything. */
async function renderTokensSection(): Promise<void> {
  const el = document.getElementById("tokens-list");
  if (!el) return;
  try {
    const data = await fetchAuthed<{ tokens: TokenEntryView[]; legacy: boolean }>("/api/tokens");
    const legacyNote = data.legacy
      ? `<p class="settings-note">A legacy plaintext <code>api_token:</code> line is still in
         <code>config.yml</code> — it migrates to hash-only storage on the next
         <code>tissue token list</code> / <code>token issue</code>.</p>`
      : "";
    const list =
      data.tokens.length === 0
        ? `<p class="placeholder">No managed tokens.</p>`
        : `<ul class="token-list">` +
          data.tokens
            .map(
              (t) => `<li>
                <span class="issue-id">${esc(t.id)}</span>
                <span>${esc(t.label)}</span>
                <span class="rec-ts">${esc(t.created)}</span>
                <button class="btn btn-reject" data-revoke="${esc(t.id)}">Revoke</button>
              </li>`
            )
            .join("") +
          `</ul>`;
    el.innerHTML = legacyNote + list;
    el.querySelectorAll<HTMLButtonElement>("[data-revoke]").forEach((b) => {
      b.addEventListener("click", async () => {
        const id = b.dataset.revoke ?? "";
        const result = document.getElementById("token-result");
        try {
          await postJson<{ revoked: string }>(
            `/api/tokens/${encodeURIComponent(id)}/revoke`,
            { actor: "human:gui" }
          );
          if (result) result.textContent = `Revoked ${id} — it now fails closed.`;
          await renderTokensSection();
        } catch (e) {
          if (result) {
            const msg = e instanceof Error ? e.message : String(e);
            result.textContent = /401|token/i.test(msg)
              ? "Revoke failed — set the API token first."
              : msg;
          }
        }
      });
    });
  } catch (e) {
    const msg = e instanceof Error ? e.message : String(e);
    el.innerHTML = `<p class="error">${esc(
      /401|token/i.test(msg)
        ? "Set the API token first (top of this page) to manage tokens."
        : msg
    )}</p>`;
  }
}

function renderInline(text: string): string {
  let s = esc(text);
  s = s.replace(/`([^`]+)`/g, "<code>$1</code>");
  s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
  s = s.replace(/\*([^*]+)\*/g, "<em>$1</em>");
  s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, (_m, label: string, href: string) => {
    const safeHref = href.replace(/"/g, "&quot;");
    return `<a href="${safeHref}" rel="noopener noreferrer" target="_blank">${label}</a>`;
  });
  return s;
}

function renderMarkdown(src: string): string {
  const out: string[] = [];
  const lines = src.split("\n");
  let i = 0;
  let listType: "ul" | "ol" | null = null;
  const closeList = () => {
    if (listType) {
      out.push(`</${listType}>`);
      listType = null;
    }
  };
  while (i < lines.length) {
    const line = lines[i];
    if (/^```/.test(line.trim())) {
      closeList();
      const buf: string[] = [];
      i++;
      while (i < lines.length && !/^```/.test(lines[i].trim())) {
        buf.push(lines[i]);
        i++;
      }
      i++;
      out.push(`<pre><code>${esc(buf.join("\n"))}</code></pre>`);
      continue;
    }
    const h = /^(#{1,3})\s+(.*)$/.exec(line);
    if (h) {
      closeList();
      out.push(`<h${h[1].length}>${renderInline(h[2])}</h${h[1].length}>`);
      i++;
      continue;
    }
    const ul = /^\s*[-*]\s+(.*)$/.exec(line);
    const ol = /^\s*\d+\.\s+(.*)$/.exec(line);
    if (ul || ol) {
      const want: "ul" | "ol" = ul ? "ul" : "ol";
      if (listType !== want) {
        closeList();
        out.push(`<${want}>`);
        listType = want;
      }
      out.push(`<li>${renderInline((ul ?? ol)![1])}</li>`);
      i++;
      continue;
    }
    if (line.trim() === "") {
      closeList();
      i++;
      continue;
    }
    if (/^\s*>\s?/.test(line)) {
      closeList();
      out.push(`<blockquote><p>${renderInline(line.replace(/^\s*>\s?/, ""))}</p></blockquote>`);
      i++;
      continue;
    }
    closeList();
    const para: string[] = [line];
    i++;
    while (i < lines.length && lines[i].trim() !== "" && !/^(#{1,3}\s|\s*[-*]\s|\s*\d+\.\s|```|\s*>\s?)/.test(lines[i])) {
      para.push(lines[i]);
      i++;
    }
    out.push(`<p>${renderInline(para.join("\n"))}</p>`);
  }
  closeList();
  return out.join("\n");
}

function editFormHtml(issue: IssueDetail): string {
  return `
    <details class="edit-box">
      <summary>Edit</summary>
      <div class="edit-fields">
        <label>Title
          <input id="edit-title" type="text" value="${esc(issue.title)}">
        </label>
        <label>Summary
          <textarea id="edit-summary" rows="3" placeholder="Short paragraph a person can grasp in under a minute — distinct from the one-line title (empty = none)">${esc(issue.summary ?? "")}</textarea>
        </label>
        <label>Type
          <select id="edit-type">
            ${TYPES.map(
              (t) =>
                `<option value="${t}"${t === (issue.type ?? "task") ? " selected" : ""}>${t}</option>`
            ).join("")}
          </select>
        </label>
        <label>Status
          <select id="edit-status">
            ${STATUSES.map(
              (s) =>
                `<option value="${s}"${s === issue.status ? " selected" : ""}>${s}</option>`
            ).join("")}
          </select>
        </label>
        <label>Parent
          <input id="edit-parent" type="text" value="${esc(issue.parent ?? "")}"
                 placeholder="feature id, e.g. IAM-42 (empty = none; task/bug only)">
        </label>
        <label>Release
          <input id="edit-release" type="text" value="${esc(issue.release ?? "")}"
                 placeholder="e.g. v1.2.0 (empty = unscheduled)">
        </label>
        <button id="edit-submit">Save changes</button>
      </div>
      <p id="edit-result" class="edit-result" aria-live="polite"></p>
    </details>`;
}

/** #251: the Sync control lives outside the collapsed edit form (sync
 * applies to any human-side change, not just form edits), with a visible
 * caption saying what it does. */
function syncRowHtml(): string {
  return `
    <div class="sync-row">
      <button id="sync-btn" class="btn" type="button"
        title="Record your manual edits to issue.md — records the exact field-level diff the agent will reconcile from">Sync</button>
      <p class="sync-caption">Record your manual edits to <code>issue.md</code> — records the
        exact field-level diff the agent will reconcile from.</p>
      <p id="sync-result" class="edit-result" aria-live="polite"></p>
    </div>`;
}

function wireEditForm(issue: IssueDetail): void {
  const submit = document.getElementById("edit-submit");
  const sync = document.getElementById("sync-btn");
  const result = document.getElementById("edit-result");
  const syncResult = document.getElementById("sync-result");
  if (!submit || !sync || !result || !syncResult) return;
  const syncResultEl = syncResult;
  submit.addEventListener("click", async () => {
    result.textContent = "…";
    const title = (document.getElementById("edit-title") as HTMLInputElement).value;
    const summary = (document.getElementById("edit-summary") as HTMLTextAreaElement).value;
    const itype = (document.getElementById("edit-type") as HTMLSelectElement).value;
    const status = (document.getElementById("edit-status") as HTMLSelectElement).value;
    const parent = (document.getElementById("edit-parent") as HTMLInputElement).value.trim();
    const release = (document.getElementById("edit-release") as HTMLInputElement).value;
    const changed =
      title !== issue.title ||
      summary !== (issue.summary ?? "") ||
      itype !== (issue.type ?? "task") ||
      status !== issue.status ||
      parent !== (issue.parent ?? "") ||
      (release || "") !== (issue.release ?? "");
    if (!changed) {
      result.textContent = "No changes — nothing to save.";
      return;
    }
    try {
      // Direct human edit (decision 4: humans are the authority on the
      // human format) guarded by the revision the form loaded with (#78).
      await postJson<{ edited: boolean }>(
        `/api/issues/${encodeURIComponent(issue.id)}/edit`,
        {
          expected_revision: issue.revision,
          title,
          summary,
          type: itype,
          status,
          parent,
          release,
          actor: "human:gui",
        }
      );
      result.textContent = "Saved — front matter updated.";
      void route();
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      result.textContent = /CONFLICT|changed while you were editing|revision/i.test(msg)
        ? "Changed while you were editing — re-open the issue and re-apply your edit. (" +
          msg.replace(/^CONFLICT:?\s*/i, "") +
          ")"
        : msg;
    }
  });
  sync.addEventListener("click", async () => {
    syncResultEl.textContent = "…";
    const summary = prompt("One-line summary of your edit (recorded with the exact field-level changes):");
    if (!summary) {
      syncResultEl.textContent = "Sync cancelled — no summary given.";
      return;
    }
    try {
      // #136: sync computes the field-level diff since the last sync
      // baseline and records it — agents reconcile from that data.
      const r = await postJson<{ synced: boolean; reason?: string; agent_run?: AgentRunOutcome | null }>(
        `/api/issues/${encodeURIComponent(issue.id)}/sync`,
        { summary, actor: "human:gui" }
      );
      if (r.synced) {
        // #137: if an agent is configured, the sync also ran it; show the outcome.
        if (r.agent_run) {
          const a = r.agent_run;
          syncResultEl.textContent = a.success
            ? `Synced — changes recorded, and the configured agent ran ok (${a.duration_ms} ms).`
            : a.timed_out
              ? `Synced — changes recorded; the configured agent timed out (recorded as a failure note).`
              : `Synced — changes recorded; the configured agent failed (exit ${a.exit_code ?? "?"}).`;
        } else {
          syncResultEl.textContent = "Synced — your changes are recorded in the agent stream for agents to reconcile from. (No agent configured — record only.)";
        }
        void route();
      } else {
        syncResultEl.textContent = r.reason ?? "Nothing to sync — no changes since the last sync.";
      }
    } catch (e) {
      syncResultEl.textContent = e instanceof Error ? e.message : String(e);
    }
  });
}

/** #170: a pending proposal rendered inside the issue's AI tab — same
 * diff + approve/reject actions as the queue card, minus the issue link
 * (we are already on that issue). */
function proposalCardDetailHtml(p: PendingProposal & { issue_id?: string }): string {
  return `<li class="proposal-card" id="proposal-${esc(p.proposal_id)}">
    <div class="proposal-head">
      <span class="proposal-id">${esc(p.proposal_id)}</span>
      <span class="proposal-field">field: <code>${esc(p.field)}</code></span>
      <span class="rec-ts">${esc(p.ts)}</span>
    </div>
    <div class="proposal-diff">
      <div class="diff-row"><span class="diff-label">current</span> <code>${esc(p.current)}</code></div>
      <div class="diff-row"><span class="diff-label">proposed</span> <code class="proposed">${esc(p.proposed)}</code></div>
    </div>
    ${p.rationale ? `<p class="proposal-rationale">${esc(p.rationale)}</p>` : ""}
    <div class="proposal-actions">
      <button class="btn btn-approve" data-issue="${esc(p.issue_id ?? "")}"
        data-proposal="${esc(p.proposal_id)}"
        title="Apply this proposed change to issue.md now (committed; clears awaiting-decision)">Approve</button>
      <button class="btn btn-reject" data-issue="${esc(p.issue_id ?? "")}"
        data-proposal="${esc(p.proposal_id)}"
        title="Decline it: issue.md stays unchanged; your reason is recorded in agent.jsonl so the agent can learn from it">Reject…</button>
      <span class="proposal-result" data-result-for="${esc(p.proposal_id)}"></span>
    </div>
    <p class="proposal-explain">
      <span><strong>Approve</strong> — apply this proposed change to <code>issue.md</code> now (committed; clears awaiting-decision).</span>
      <span><strong>Reject</strong> — decline it: <code>issue.md</code> stays unchanged; your reason is recorded in <code>agent.jsonl</code> so the agent can learn from it.</span>
    </p>
  </li>`;
}

/** Tab bar for the issue detail's Human/AI split (#170). */
function bindDetailTabs(id: string, active: "human" | "ai"): void {
  document.querySelectorAll<HTMLButtonElement>(".tab").forEach((b) => {
    b.addEventListener("click", () => {
      const t = b.dataset.tab;
      if (t === active) return;
      window.location.hash =
        t === "ai"
          ? `#/issue/${encodeURIComponent(id)}/ai`
          : `#/issue/${encodeURIComponent(id)}`;
    });
  });
}

/** #170: issue detail with a Human / AI tab split — the human format
 * (front matter + body, editable) on one side, the agent stream,
 * proposals, and last-touch state on the other. */
async function renderDetail(id: string, tab: "human" | "ai" = "human"): Promise<void> {
  const el = app();
  if (!el) return;
  try {
    const data = await fetchJson<{ issue: IssueDetail }>(
      `/api/issues/${encodeURIComponent(id)}`
    );
    const issue = data.issue;
    // #244: the header carries id/title with type/status/project badges
    // inline; the remaining front-matter fields render as a compact
    // metadata strip under the header (not a 10-row dl).
    const metaStrip = [
      [
        "parent",
        issue.parent
          ? `<a class="issue-link" href="#/issue/${encodeURIComponent(issue.parent)}">${esc(issue.parent)}</a>`
          : "—",
      ],
      ["release", esc(issue.release ?? "—")],
      ["tags", issue.tags.length ? esc(issue.tags.join(", ")) : "—"],
      ["last touch", lastTouchBadge(issue)],
      ["created", esc(issue.created)],
      ["updated", esc(issue.updated)],
    ]
      .map(([k, v]) => `<span class="meta-item"><span class="meta-k">${k}</span>${v}</span>`)
      .join("");

    // #211: a feature lists its child tasks/bugs (derived from `parent`).
    let children: IssueSummary[] = [];
    if ((issue.type ?? "task") === "feature") {
      try {
        const fresh = await fetchJson<{ issues: IssueSummary[] }>("/api/issues");
        children = fresh.issues.filter((i) => i.parent === issue.id);
      } catch {
        children = allIssues.filter((i) => i.parent === issue.id);
      }
    }
    const childrenHtml =
      (issue.type ?? "task") === "feature"
        ? `<section class="children">
        <h3>Tasks / bugs in this feature (${children.length})</h3>
        ${
          children.length > 0
            ? `<ul class="issue-list">${children.map(rowHtml).join("")}</ul>`
            : `<p class="placeholder">No children yet — create a task or bug with parent ${esc(issue.id)}.</p>`
        }
      </section>`
        : "";

    // AI side (#170): pending proposals + the agent stream (#98 AC4, all
    // record types, collapsed by default — heavy agent activity must not
    // break readability, #3).
    let proposals: PendingProposal[] = [];
    try {
      proposals = await fetchJson<PendingProposal[]>(
        `/api/issues/${encodeURIComponent(id)}/proposals`
      );
    } catch {
      // unreadable stream: the proposals section says so below
    }
    let records: StreamRecord[] = [];
    try {
      records = await fetchJson<StreamRecord[]>(
        `/api/issues/${encodeURIComponent(id)}/records`
      );
    } catch {
      // no stream or unreadable: the timeline section says so below
    }
    const timelineRows = records
      .map(
        (r) => `<details class="timeline-record">
        <summary>
          <span class="rec-type">${esc(String(r.data.type ?? "?"))}</span>
          <span class="rec-actor">${esc(r.actor)}</span>
          <span class="rec-ts">${esc(r.ts)}</span>
        </summary>
        <pre class="rec-data">${esc(JSON.stringify(r.data, null, 2))}</pre>
      </details>`
      )
      .join("");
    const timeline = `
      <section class="timeline">
        <h3>Agent stream (${records.length} record${records.length === 1 ? "" : "s"}, collapsed)</h3>
        ${records.length > 0 ? timelineRows : `<p class="placeholder">No agent records yet.</p>`}
      </section>`;
    // #252: human-side history — the issue's git commits, newest first,
    // in a collapsible section like the stream. Drafts get valid JSON ([])
    // from the same endpoint (#249 lesson).
    let history: HistoryEntry[] = [];
    try {
      history = await fetchJson<HistoryEntry[]>(
        `/api/issues/${encodeURIComponent(id)}/history`
      );
    } catch {
      // unreadable: the section's empty state shows below
    }
    const historyHtml = `
      <section class="history">
        <details class="history-box">
          <summary>History (${history.length} commit${history.length === 1 ? "" : "s"}, newest first)</summary>
          ${
            history.length > 0
              ? `<ul class="history-list">${history
                  .map(
                    (h) => `<li class="history-row"><code>${esc(h.sha)}</code>
                        <span class="rec-ts">${esc(h.ts)}</span>
                        <span class="rec-actor">${esc(h.actor)}</span>
                        <span class="history-summary">${esc(h.summary)}</span></li>`
                  )
                  .join("")}</ul>`
              : `<p class="placeholder">No history yet.</p>`
          }
        </details>
      </section>`;
    const proposalsHtml = `
      <section class="proposals">
        <h3>Proposals (${proposals.length} pending)</h3>
        ${
          proposals.length > 0
            ? `<ul class="proposal-list">${proposals
                .map((p) => proposalCardDetailHtml({ ...p, issue_id: id }))
                .join("")}</ul>`
            : `<p class="placeholder">No pending proposals. <a class="issue-link" href="#/review">Open the queue</a></p>`
        }
      </section>`;
    // #189: surface the last agent-run outcome as a visible banner on the AI
    // tab (in addition to the stream record).
    const lastAgentRun = [...records]
      .reverse()
      .find((r) => r.data?.type === "agent-run");
    const agentBanner = lastAgentRun
      ? (() => {
          const d = lastAgentRun.data as Record<string, unknown>;
          const failed = d.timed_out === true || (d.exit_code !== undefined && d.exit_code !== 0);
          const msg = failed
            ? `agent run failed: ${d.timed_out === true ? `timeout after ${d.timeout_sec ?? "?"}s` : `exit ${d.exit_code}`}`
            : `agent run ok: exit ${d.exit_code ?? "?"} in ${d.duration_ms ?? "?"} ms`;
          return `<p class="agent-banner ${failed ? "error" : "ok"}">${esc(msg)}</p>`;
        })()
      : "";
    const aiPane = `
      ${agentBanner}
      <dl class="front-matter">
        <dt>last touch</dt><dd>${lastTouchBadge(issue)}</dd>
        ${
          issue.tags.includes(NEEDS_REVIEW)
            ? `<dt>awaiting decision</dt><dd><a class="issue-link" href="#/review">open the queue</a></dd>`
            : ""
        }
      </dl>
      ${proposalsHtml}
      ${timeline}`;
    // #244: body is the primary content in a bounded card directly under the
    // metadata strip; children get their own section; the edit form stays a
    // collapsed secondary <details> block below the body.
    const humanPane = `
      <div class="meta-strip">${metaStrip}</div>
      <section class="body-card"><div class="body">${renderMarkdown(issue.body)}</div></section>
      ${childrenHtml}
      ${editFormHtml(issue)}
      ${syncRowHtml()}
      ${historyHtml}`;

    el.innerHTML = `
      <a class="back-link" href="#/issues">&larr; All issues</a>
      <article class="detail">
        <h2 class="detail-title">${esc(issue.id)} — ${esc(issue.title)}</h2>
        <div class="detail-badges">
          ${typeBadgeHtml(issue)}
          <span class="status ${statusClass(issue.status)}">${esc(issue.status)}</span>
          <span class="badge project-badge" title="project (id prefix)">${esc(projectOf(issue.id))}</span>
          ${badgeHtml(issue.tags)}
        </div>
        ${issue.summary ? `<p class="detail-summary">${esc(issue.summary)}</p>` : ""}
        ${tokenBarHtml()}
        <div class="tabs" role="tablist">
          <button class="tab${tab === "human" ? " active" : ""}" data-tab="human" role="tab">Human</button>
          <button class="tab${tab === "ai" ? " active" : ""}" data-tab="ai" role="tab">AI${
            proposals.length > 0 ? ` (${proposals.length} awaiting decision)` : ""
          }</button>
        </div>
        ${tab === "ai" ? aiPane : humanPane}
      </article>`;
    bindTokenBar();
    bindDetailTabs(id, tab);
    if (tab === "ai") {
      bindProposalActions();
    } else {
      wireEditForm(issue);
    }
  } catch (e) {
    el.innerHTML = `<p class="error">${esc(e instanceof Error ? e.message : String(e))}</p>`;
  }
}

/** Highlight the active nav link for the current view. */
function updateNav(view: string): void {
  document.querySelectorAll<HTMLElement>(".nav-link").forEach((a) => {
    a.classList.toggle("active", a.dataset.view === view);
  });
  document.querySelectorAll<HTMLElement>(".filter-link").forEach((a) => {
    if (a.dataset.status !== undefined) {
      a.classList.toggle("active", a.dataset.status === activeStatus());
    }
    // #211: type filter links.
    if (a.dataset.type !== undefined) {
      a.classList.toggle("active", a.dataset.type === activeType());
    }
  });
}

async function loadIssues(): Promise<void> {
  try {
    const data = await fetchJson<{ issues: IssueSummary[] }>("/api/issues");
    allIssues = [...data.issues].sort((a, b) => issueNumber(a.id) - issueNumber(b.id));
    // #175/#172: refresh the cached project list too — the new-issue form's
    // project selector reads it.
    // #175/#178: refresh the cached project list too (switcher + Projects
    // page + new-issue selector all read it).
    try {
      cachedProjects = await loadProjects();
    } catch {
      cachedProjects = [];
    }
    void populateProjectSelect(allIssues);
  } catch (e) {
    const el = app();
    if (el) el.innerHTML = `<p class="error">${esc(e instanceof Error ? e.message : String(e))}</p>`;
  }
}

async function route(): Promise<void> {
  const hash = window.location.hash || "#/issues";
  const detail = /^#\/issue\/([^/]+)(?:\/(ai))?$/.exec(hash);
  if (detail) {
    updateNav("");
    await renderDetail(decodeURIComponent(detail[1]), detail[2] === "ai" ? "ai" : "human");
    return;
  }
  const releaseDetail = /^#\/releases\/([^/]+)$/.exec(hash);
  if (releaseDetail) {
    updateNav("releases");
    await renderReleaseDetail(decodeURIComponent(releaseDetail[1]));
    return;
  }
  await loadIssues();
  // #201: #/issues?project=<prefix> (project row links) selects the project.
  const q = hash.split("?")[1];
  if (q) {
    const p = new URLSearchParams(q).get("project");
    const select = document.getElementById("project-select") as HTMLSelectElement | null;
    if (p && select && Array.from(select.options).some((o) => o.value === p)) {
      select.value = p;
    }
  }
  const view = /^#\/(review|releases|projects|settings)/.exec(hash);
  if (view && view[1] === "review") {
    updateNav("review");
    await renderReviewQueue();
    return;
  }
  if (view && view[1] === "releases") {
    updateNav("releases");
    renderReleases();
    return;
  }
  if (view && view[1] === "projects") {
    updateNav("projects");
    await renderProjects();
    return;
  }
  if (view && view[1] === "settings") {
    updateNav("settings");
    await renderSettings();
    return;
  }
  updateNav("issues");
  renderIssueList();
}

function renderAuthStatus(): void {
  const el = document.getElementById("auth-status");
  if (!el) return;
  if (currentUser) {
    el.innerHTML = `<span>Signed in as <strong>${esc(currentUser)}</strong></span>
      <button id="logout-btn" class="btn btn-ghost" type="button">Logout</button>`;
    document.getElementById("logout-btn")?.addEventListener("click", () => void logout());
  } else if (accountsEnabled && getToken()) {
    el.innerHTML = "<span>Agent token active</span>";
  } else {
    el.textContent = "";
  }
}

function renderLogin(): void {
  const el = app();
  if (!el) return;
  authAllowed = false;
  el.innerHTML = `<section class="login-card">
    <h2>Sign in</h2>
    <form id="login-form">
      <label for="login-username">Username</label>
      <input id="login-username" name="username" autocomplete="username" required>
      <label for="login-password">Password</label>
      <input id="login-password" name="password" type="password" autocomplete="current-password" required>
      <button class="btn btn-primary" type="submit">Sign in</button>
      <p id="login-result" class="edit-result" aria-live="polite"></p>
    </form>
    <details>
      <summary>Agent token</summary>
      ${settingsTokenBarHtml()}
    </details>
  </section>`;
  document.getElementById("login-form")?.addEventListener("submit", (event) => {
    event.preventDefault();
    void login();
  });
  bindTokenBar();
}

async function refreshAuthState(): Promise<boolean> {
  try {
    const res = await fetch("/api/me", { method: "GET", headers: bearerHeaders() });
    if (!res.ok) throw new Error(`auth status failed: ${res.status}`);
    const me = (await res.json()) as MeInfo;
    accountsEnabled = me.accounts_enabled;
    currentUser = me.authenticated ? (me.username ?? "") : "";
    csrfToken = me.authenticated ? (me.csrf_token ?? "") : "";
    authAllowed = !accountsEnabled || me.authenticated || getToken().length > 0;
  } catch {
    currentUser = "";
    csrfToken = "";
    authAllowed = false;
  }
  renderAuthStatus();
  return authAllowed;
}

async function routeWithAuth(): Promise<void> {
  if (await refreshAuthState()) {
    await route();
  } else {
    renderLogin();
  }
}

async function login(): Promise<void> {
  const username = (document.getElementById("login-username") as HTMLInputElement).value.trim();
  const passwordInput = document.getElementById("login-password") as HTMLInputElement;
  const result = document.getElementById("login-result")!;
  if (!username || !passwordInput.value) {
    result.textContent = "Username and password are required.";
    return;
  }
  try {
    const res = await fetch("/api/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ username, password: passwordInput.value }),
    });
    const data = (await res.json().catch(() => null)) as (MeInfo & { error?: string }) | null;
    if (!res.ok) {
      result.textContent = data?.error ?? `Sign-in failed: ${res.status}`;
      return;
    }
    currentUser = data?.username ?? username;
    csrfToken = data?.csrf_token ?? "";
    accountsEnabled = true;
    authAllowed = true;
    passwordInput.value = "";
    renderAuthStatus();
    await route();
  } catch (e) {
    result.textContent = e instanceof Error ? e.message : String(e);
  }
}

async function logout(): Promise<void> {
  try {
    await postJson<{ authenticated: boolean }>("/api/logout", {});
  } catch {
    return;
  }
  currentUser = "";
  csrfToken = "";
  allIssues = [];
  cachedProjects = [];
  await routeWithAuth();
}

/** #143: footer line `tissue vX · API vN · LICENSE`, fetched from
 * /api/meta on every load; the served HTML already carries the
 * compiled-in version as the fallback if the fetch fails. */
async function loadMetaFooter(): Promise<void> {
  const el = document.getElementById("app-footer");
  if (!el) return;
  try {
    const meta = await fetchJson<MetaInfo>("/api/meta");
    const link = meta.license_url
      ? ` <a href="${esc(meta.license_url)}" rel="noopener noreferrer" target="_blank">${esc(meta.license)}</a>`
      : esc(meta.license);
    // #202: the version tag links to that release's notes page.
    const release = `https://github.com/huukit/tissue/releases/tag/v${meta.version}`;
    el.innerHTML = `tissue <a href="${esc(release)}" rel="noopener noreferrer" target="_blank">v${esc(meta.version)}</a> · API ${esc(meta.api_version)} · ${link}`;
  } catch {
    // meta unavailable: keep the compiled-in fallback already in the HTML
  }
}

function init(): void {
  void loadMetaFooter();
  const select = document.getElementById("project-select");
  if (select) {
    select.addEventListener("change", () => {
      const el = app();
      if (el && /^#\/(issues)?$/.test(window.location.hash || "#/issues")) {
        renderIssueList();
      }
    });
  }
  bindNewProject();
  window.addEventListener("hashchange", () => void routeWithAuth());
  void routeWithAuth();
}

init();
