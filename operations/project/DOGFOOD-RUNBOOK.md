# Dogfood cutover runbook (#3)

Status: draft for PO review (#163). **Merging this document does not authorize
cutover.** The owner must close the open gates below and explicitly approve the
cutover date. Unless a full URL is given, `#NN` references in this document
refer to the source GitHub tracker, `huukit/tissue`.

This is the cutover-day procedure for switching tissue's own issue tracking
from GitHub Issues to a standalone tissue issue repo, plus rollback and the
two-week keep/kill evaluation mapped to #3's acceptance criteria. PRs and CI
remain on GitHub.

## Preconditions (all required before cutover day)

- [ ] [#140 owner smoke pass](https://github.com/huukit/tissue/issues/140) is
  green on the deployment box. **OPEN, owner-side.**
- [x] [#159 token lifecycle](https://github.com/huukit/tissue/issues/159) and
  [#192 token-bound actors](https://github.com/huukit/tissue/issues/192) are
  closed/done.
- [ ] [#149 repo rules](https://github.com/huukit/tissue/issues/149) are active:
  owner-only PR approval and restricted `v*` tag pushes. **OPEN, owner-side —
  GitHub Settings → Branches/Rulesets.**
- [x] [#162 import hardening](https://github.com/huukit/tissue/issues/162)
  landed in PR #300.
- [ ] A **fresh** full-repo dry-run report from the intended cutover commit has
  zero failures and reviewed id mappings, state counts, label/tag mappings,
  dropped labels, and skips. The older `163/163 issues, 0 failures, 642
  comments` result is historical evidence, not current cutover evidence.
- [ ] A scratch full import using `--write` has been reviewed: spot-check 10
  issues, including the current coordination issue TIS-232, its comments,
  statuses, tags, and provenance links.
- [ ] `tissue serve` on loopback and the GUI write loop are verified on that
  scratch repo: agent create/propose, human approve/reject, human edit, and
  sync. Agent record append currently requires HTTP; see the
  [agent workflow](../../docs/agent-workflow.md).
- [ ] The PO has decided whether to accept the current HTTP record-append
  deviation from #3's CLI-only goal or require a CLI append command first.
- [ ] The PO has given explicit cutover approval after all gates are green.

Run the fresh dry run from the code checkout. It is read-only with respect to
the issue repo; a full-repo run is quota-heavy and must be approved before it
is executed:

```sh
cd "$HOME/src/tissue"
scratch=$(mktemp -d)
tools/import_github_issues.py --repo huukit/tissue --all \
  --out "$scratch/repo" --id-prefix TIS \
  --report "$scratch/report.json"
jq '{counts,by_state,dropped_labels,failures,skipped}' "$scratch/report.json"
test ! -e "$scratch/repo"
```

The Python importer is dry-run by default and writes the full JSON report to
stdout unless `--report` is supplied. The final `test` proves that this dry run
did not create the issue repo. Repeat the report review on cutover day if the
source tracker or importer changed.

Create and review the scratch **write** import only after that report is
accepted:

```sh
cd "$HOME/src/tissue"
tissue init --project tissue --dir "$scratch/repo" --id-prefix TIS
tools/import_github_issues.py --repo huukit/tissue --all \
  --out "$scratch/repo" --id-prefix TIS --write \
  --report "$scratch/write-report.json"
jq '{counts,by_state,dropped_labels,failures,skipped}' "$scratch/write-report.json"
tissue --repo "$scratch/repo" list --all
tissue --repo "$scratch/repo" show TIS-232
git -C "$scratch/repo" status --short
git -C "$scratch/repo" log --oneline --decorate -20
```

`tissue init` supplies the project/prefix configuration; the Python `--write`
pass adds issue bodies, comments as `agent.jsonl` observation records, and one
import-batch commit. Expected `git status --short` output is empty.

For the loopback GUI check, run this in one shell and use a second shell for
the CLI/API checks:

```sh
tissue --repo "$scratch/repo" serve --bind 127.0.0.1 --port 7323
```

```sh
curl --fail --silent --show-error http://127.0.0.1:7323/api/meta | jq .
```

## Cutover day

1. **Freeze GitHub Issues.** Post an archive note naming the PO-approved date:
   "Issues move to the tissue repo on that date; this tracker is archive-only
   from then. PRs and CI stay on GitHub." For example, after approval of the
   example date below, the owner can announce it on coordination issue #232:

   ```sh
   cutover_date=2027-01-15
   gh issue comment 232 --repo huukit/tissue \
     --body "Issues move to the tissue repo on $cutover_date; this tracker is archive-only from then. PRs and CI stay on GitHub."
   ```

   Replace the example date with the approved date. Do not close or lock the
   GitHub repository; PRs, CI, and existing GitHub URLs must keep resolving.

2. **Create the real issue repo and import the full archive.** Run from the
   code checkout with `gh` installed and authenticated (`gh auth status`). The
   target must not already exist:

   ```sh
   code_repo="$HOME/src/tissue"
   issue_repo="$HOME/tissue-issues"
   report_dir=$(mktemp -d)
   cd "$code_repo"
   gh auth status
   test ! -e "$issue_repo"
   tissue init --project tissue --dir "$issue_repo" --id-prefix TIS
   tools/import_github_issues.py --repo huukit/tissue --all \
     --out "$issue_repo" --id-prefix TIS --write \
     --report "$report_dir/import-report.json"
   jq '{counts,by_state,dropped_labels,failures,skipped}' "$report_dir/import-report.json"
   tissue --repo "$issue_repo" list --all
   git -C "$issue_repo" status --short
   ```

   Review the report before announcing success: `failures` must be empty and
   every dropped label or skip must be understood. On the testing box, run the
   commands as the unprivileged `tissue` user rather than root; `sudo` may drop
   `gh` from `PATH` (#226, #132).

   This two-command path is intentional. The alternative Rust command
   `tissue init --from-github huukit/tissue --dir "$issue_repo" --id-prefix TIS`
   initializes and imports issue bodies, but the current Rust importer does
   **not** fetch comments. It also refuses to run when `.tissue` already
   exists. For a comment-preserving import or a re-import into an initialized
   repo, use `tools/import_github_issues.py --write` as above. Re-import skips
   existing ids and creates no commit when nothing changed; replacement
   requires both `--write --force` and a fresh review.

3. **Set up the remote.** Use a filesystem remote as origin for offline-capable
   operation:

   ```sh
   issue_repo="$HOME/tissue-issues"
   if [ ! -d /srv/tissue-remote ]; then
     git init --bare /srv/tissue-remote
   fi
   git -C "$issue_repo" remote add origin /srv/tissue-remote
   git -C "$issue_repo" push -u origin main
   ```

   An optional off-box backup is a separate remote, not a replacement for the
   archive. After the owner creates an empty **private** GitHub repository named
   `tissue-issues`, add and push it explicitly:

   ```sh
   git -C "$issue_repo" remote add backup git@github.com:huukit/tissue-issues.git
   git -C "$issue_repo" push backup main
   ```

4. **Create accounts and point agents at the tissue repo.** Follow the
   [agent workflow](../../docs/agent-workflow.md). Issue each secret out of
   band; tokens are printed once and must never be committed, posted in chat,
   or placed in tickets:

   ```sh
   issue_repo="$HOME/tissue-issues"
   tissue --repo "$issue_repo" account add alice --actor human:alice
   tissue --repo "$issue_repo" token issue --label human:alice
   tissue --repo "$issue_repo" token issue --label agent:dev-1
   tissue --repo "$issue_repo" account list
   tissue --repo "$issue_repo" token list
   ```

   `account add` prompts without echo. The human token is optional when the
   browser uses an account session. Each agent gets its own `agent:*` managed
   token; the API derives its workflow actor from that token label. Before the
   first account, API reads are tokenless and writes require a bearer token.
   Afterwards, API reads require session-or-bearer; browser writes also require
   CSRF, while bearer writes remain CSRF-exempt.

5. **Sanity pass on loopback.** Expected `git status --short` output is empty,
   imported issues have the reviewed statuses/tags, and the needs-review queue
   is empty because the importer drops the reserved `needs-review` label:

   ```sh
   issue_repo="$HOME/tissue-issues"
   tissue --repo "$issue_repo" list --all
   tissue --repo "$issue_repo" show TIS-232
   git -C "$issue_repo" status --short
   git -C "$issue_repo" log --oneline --decorate -20
   tissue --repo "$issue_repo" serve --bind 127.0.0.1 --port 7323
   ```

   In a second shell:

   ```sh
   curl --fail --silent --show-error http://127.0.0.1:7323/api/meta | jq .
   ```

6. **Announce in a tissue-native issue.** `TIS-9001` is an example; choose an
   unused id and include the final report and runbook links:

   ```sh
   issue_repo="$HOME/tissue-issues"
   tissue --repo "$issue_repo" create TIS-9001 "Dogfood cutover completed" \
     --body "Cutover completed. Runbook: https://github.com/huukit/tissue/blob/main/operations/project/DOGFOOD-RUNBOOK.md"
   tissue --repo "$issue_repo" push
   ```

## Daily loops after cutover

- **Human:** `tissue list --all` → triage; use the GUI needs-review queue or
  CLI to approve/reject; edit `issue.md`, then
  `tissue sync TIS-42 --summary "reason" --actor human:alice`. Sync records the
  field-level diff and runs the configured agent hook (#137).
- **Agent:** read and propose with the CLI, append working records through the
  authenticated loopback API, and never write `issue.md` or approve/reject.
  The current lack of a CLI record-append command is an explicit deviation
  from a CLI-only loop; see the [agent workflow](../../docs/agent-workflow.md)
  and the four-case contract (#139).
- **Multi-machine:** `tissue pull` before work and `tissue push` after —
  rebase-only, never merge commits (#110).

## What happens to PR/CI references

GitHub PRs and CI stay on GitHub; only issue tracking moves. Imported issue
bodies retain their original text and a full GitHub provenance URL. Plain
`#NN` text in an imported body is **not** rewritten and must not be assumed to
resolve across trackers: in the original body it may have meant a GitHub issue
or PR, while a tissue-native id looks like `TIS-42`.

New tissue issues must use full URLs for GitHub references, for example
`https://github.com/huukit/tissue/pull/300` or
`https://github.com/huukit/tissue/issues/232`, and tissue ids for tissue-native
references. This preserves provenance instead of relying on ambiguous `#NN`
lookup.

## Rollback (to GitHub Issues)

1. Post a "back on GitHub Issues" note and unfreeze the source tracker.
2. Stop `tissue serve` and agent writers. Preserve `~/tissue-issues`, its git
   history, and its remotes as the tissue archive; do **not** routinely remove
   `origin` or delete the filesystem remote.
3. Revoke write credentials, using the actual ids shown by the list commands
   (`tok-01` and `alice` below are examples):

   ```sh
   issue_repo="$HOME/tissue-issues"
   tissue --repo "$issue_repo" token list
   tissue --repo "$issue_repo" token revoke tok-01
   tissue --repo "$issue_repo" account list
   tissue --repo "$issue_repo" account remove alice --actor human:alice
   ```

4. New issues go to GitHub again. The tissue repo remains readable forever as
   a plain git archive; retaining its remotes preserves backup and provenance.

## Two-week keep/kill evaluation (mapped to #3 ACs)

Run this review after 14 days of real use; decide keep/kill with evidence:

| #3 AC | Evidence source | Keep criterion |
|---|---|---|
| AC1 all new work in tissue repo | `tissue list --all` vs frozen GitHub Issues | **100%** of new work is created in tissue; every exception is documented and resolved |
| AC2 end-to-end loop on real work | git log: syncs, proposals, approvals with actors | every proposed agent human-format change has a human approve/reject decision and every applied change went through propose→approve; zero direct agent writes to `issue.md`; every HTTP record append is counted as a CLI-only deviation, not omitted from the evidence |
| AC3 legible git log | `git log --oneline` of the issue repo | a human can reconstruct what happened and who did it from commit subjects alone |
| AC4 clean `tissue show` under heavy agent activity | pick the 3 most agent-active issues | front matter + body remain readable; stream volume stays in `agent.jsonl`/timeline |
| AC5 evidence-based decision | this table filled with numbers + a short write-up posted as a tissue issue | keep if AC1–AC4 hold; kill/rollback per above if the loop adds friction humans route around |

## Open choices (PO calls at cutover)

- Open-only vs full archive import — recommendation: full archive, including
  comments, using the initialized-repo plus Python `--write` path above.
- Hosting: filesystem remote as origin, with an optional private GitHub remote
  as backup.
- CLI-only validation: accept and measure the current HTTP record-append
  deviation, or require a CLI append command before claiming that part of #3.
