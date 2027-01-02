# Release runbook

Maintainer procedure for cutting `vX.Y.Z`. The PO executes the release after the required Tester PASS and merge approvals. Replace `X.Y.Z` with the new workspace version and `<release-run-id>` with the release run's database ID; record the actual commit SHAs and CI run URLs in the release announcement.

Release cuts are fast-forward-only. Do not force-push a branch or tag, move a published tag, or delete a remote tag. Implementation PRs use `vibe/<slug>-<issue>` and merge only after green merge-ref CI, Tester PASS, and PO approval.

## 1. Pre-flight

- [ ] All PRs intended for the release are merged; their closing issues are closed. Review remaining open PRs/issues and record intentional exceptions such as parked trials.
- [ ] `main` is clean, current, and linear. No merge commits are present.
- [ ] A recorded `ci.yml` run on the exact current `main` head is green.
- [ ] The release scope and version number have PO approval.

```sh
git fetch origin main
git checkout main
git merge --ff-only origin/main
test -z "$(git status --porcelain)"
test -z "$(git log --merges --format=%H HEAD)"

gh pr list --repo huukit/tissue --state open
gh issue list --repo huukit/tissue --state open
gh run list --repo huukit/tissue --workflow ci.yml --branch main --limit 10 \
  --json databaseId,headSha,status,conclusion,url
```

Confirm that one listed successful run has `headSha` equal to `git rev-parse HEAD`. Save its URL for the announcement. If the base is red or the history is not linear, stop and resolve that before versioning.

## 2. Bump version, lockfile, and man page

1. Edit `[workspace.package].version` in `src/Cargo.toml` to `X.Y.Z`.
2. From `src/`, let Cargo update the workspace package entries in `src/Cargo.lock`, then verify the locked workspace:

   ```sh
   cd src
   cargo check --workspace
   cargo check --workspace --locked
   ```

3. Regenerate the man page from the clap definition and inspect the resulting diff:

   ```sh
   cargo run -q -p tissue-cli --example gen-man --locked
   cd ..
   git diff -- src/Cargo.toml src/Cargo.lock docs/man/tissue.1
   git diff --check
   ```

4. Update `ROADMAP.md` or product state when the release scope requires it, and stage those additional files explicitly. Commit the required version files without using `git add -A`:

   ```sh
   git add -- src/Cargo.toml src/Cargo.lock docs/man/tissue.1
   # If changed: git add -- operations/project/ROADMAP.md
   git commit -m "Workspace version bump to X.Y.Z" -m "Refs #1" -m "Refs #232"
   ```

5. Re-run the generator after committing and prove the checked-in man page is fresh:

   ```sh
   cd src
   cargo run -q -p tissue-cli --example gen-man --locked
   cd ..
   git diff --exit-code -- docs/man/
   test -z "$(git status --porcelain)"
   ```

The release workflow independently enforces both the tag/workspace-version match and man-page freshness. Do not tag until those checks and CI pass on the bump commit.

## 3. Push the bump and tag the exact green head

```sh
git push origin main
gh run list --repo huukit/tissue --workflow ci.yml --branch main --limit 10 \
  --json databaseId,headSha,status,conclusion,url
```

If the push is rejected as non-fast-forward, stop. Do not rebase or force-push during the release; return to the PO for a new approved base.

Wait for a green `ci.yml` run whose `headSha` is the bump commit. Confirm `vX.Y.Z` does not already exist locally or remotely, then create a lightweight tag at that exact head:

```sh
git tag vX.Y.Z HEAD
git push origin vX.Y.Z
```

The tag must be `v` plus the workspace version. A mismatch fails the release workflow's version guard.

## 4. Verify the workflow and published release

1. Find and watch the tag's `release.yml` run; record its URL:

   ```sh
   gh run list --repo huukit/tissue --workflow release.yml --limit 10 \
     --json databaseId,headSha,status,conclusion,url
   gh run watch <release-run-id> --repo huukit/tissue --exit-status
   ```

2. Verify the release is published, not draft, and `releases/latest` points to it:

   ```sh
   gh release view vX.Y.Z --repo huukit/tissue \
     --json tagName,isDraft,publishedAt,assets
   gh api repos/huukit/tissue/releases/latest \
     --jq '{tag_name,draft,published_at}'
   ```

3. Require all six versioned assets:

   - `tissue-vX.Y.Z-x86_64-unknown-linux-musl.tar.gz` and `.sha256`
   - `tissue-vX.Y.Z-x86_64-pc-windows-msvc.zip` and `.sha256`
   - `tissue-vX.Y.Z-aarch64-apple-darwin.tar.gz` and `.sha256`

4. Download the set and verify every sidecar against its archive:

   ```sh
   verify="$(mktemp -d)"
   gh release download vX.Y.Z --repo huukit/tissue \
     --pattern 'tissue-vX.Y.Z-*' --dir "$verify"
   (cd "$verify" && sha256sum --check ./*.sha256)
   ```

Do not announce or hand off a release with a failed job, a draft release, a missing asset, or a sidecar mismatch.

## 5. Owner smoke and box verification

Post a short `vX.Y.Z published; owner smoke starting` note on #232 with the bump head, main CI run, release run, and release links. Hand the following checklist to the owner (#140 pattern):

- [ ] **Auto-upgrade:** the testing box picks up the published release within 15 minutes through `tissue-upgrade.timer`; the installed binary reports `X.Y.Z`, `tissue.service` is active, and no unit-staleness or rollback warning is unresolved.
- [ ] **GUI write loop:** browse, create, edit, sync, propose, approve, and reject using the configured human account or agent token; expected issue mutations appear as actor-attributed git commits.
- [ ] **Conflict path:** incompatible edits on two machines produce the documented rebase/conflict behaviour; resolution leaves linear history and a fast-forward push.
- [ ] **Rollback:** restore `tissue.previous` as described below, verify the previous binary and service, then restore the intended release before finishing the smoke.
- [ ] **Loopback:** `ss -ltnp` shows the tissue viewer on `127.0.0.1:7323` and no new public listener. Internet exposure and the #149/#277 owner cutover are separate gates, not part of this runbook.

After the smoke, post the final announcement on #232 with the checklist evidence and any deviations. See [the deployment guide](../../deploy/README.md) for box-specific inspection and troubleshooting.

## 6. Rollback

### Testing box

Stop automatic upgrades before restoring the previous binary so the timer cannot immediately replace it:

```sh
sudo systemctl stop tissue-upgrade.timer tissue-upgrade.service
sudo systemctl stop tissue.service
sudo cp -f /opt/tissue/bin/tissue.previous /opt/tissue/bin/tissue
sudo systemctl start tissue.service
/opt/tissue/bin/tissue --version
sudo systemctl is-active tissue.service
```

Keep the timer stopped until the intended version is restored. Re-enable it only after the box is back on the release the PO wants users to receive:

```sh
sudo systemctl start tissue-upgrade.timer
```

### GitHub release

Do not re-tag, delete a tag, or force-push. The PO may mark the broken release as draft so `releases/latest` falls back to the previous published non-draft release; record that action and verify:

```sh
gh api repos/huukit/tissue/releases/latest --jq '{tag_name,draft,published_at}'
```

Announce the rollback on #232 and fix forward with a new approved patch version. A published tag is immutable in this procedure.

## 7. v0.1.5 historical notes

The original #148 smoke scope for v0.1.5 was the settings/agent hook (#137), real sync diff (#136), derived last-touch (#138), GUI create actions (#134/#135), and `/api/meta` (#143), with the owner checklist in #140.

The actual v0.1.5 tag (`862f3c8`) predates the current lockfile, man-page, and six-asset guards and changed only `src/Cargo.toml`. It is historical evidence, not proof that this consolidated runbook was followed. Record any future deviation in the release announcement and update this runbook after PO review.

## References

- [Release workflow](../../.github/workflows/release.yml)
- [Deployment and upgrade guide](../../deploy/README.md)
- [Getting started and release verification](../../docs/getting-started.md)
- [Roadmap](ROADMAP.md)
