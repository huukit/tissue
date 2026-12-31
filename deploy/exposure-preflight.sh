#!/usr/bin/env bash
# exposure-preflight.sh <repo-dir> — pre-exposure gate (#282, from the #278
# internet-threat-model review; called by the #277 proxy setup before the
# repo is exposed on the internet).
#
# Exit 0 (with short OK lines) when the repo is safe to expose; exit 1 with
# DENY lines + remediation when it is not. Checks:
#   (a) no legacy plaintext `api_token:` in git-tracked .tissue/config.yml
#       (hash-only `tokens:` entries are fine at rest, #159 model);
#   (b) .gitignore covers agent secrets, accounts, sessions, and **/*.tmp;
#   (c) if .tissue/accounts.yml exists (#276), every password entry is an
#       argon2id hash, never plaintext; secret files are never tracked.
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <repo-dir>" >&2
    exit 2
fi

REPO_DIR=$1
if [ ! -d "$REPO_DIR" ]; then
    echo "preflight: not a directory: $REPO_DIR" >&2
    exit 2
fi

CONFIG="$REPO_DIR/.tissue/config.yml"
ACCOUNTS="$REPO_DIR/.tissue/accounts.yml"
GITIGNORE="$REPO_DIR/.gitignore"

fail=0

deny() {
    echo "DENY: $*" >&2
    fail=1
}

ok() {
    echo "ok: $*"
}

if [ ! -d "$REPO_DIR/.tissue" ]; then
    deny "$REPO_DIR is not a tissue repo (no .tissue/ directory)"
else
    ok "$REPO_DIR is a tissue repo"
fi

# (a) legacy plaintext api_token in the git-tracked config. A `sha256:`-
# prefixed value is the accepted legacy form; anything else non-empty is a
# plaintext secret at rest in a tracked file.
if [ -f "$CONFIG" ]; then
    legacy_line=$(awk '
        /^[[:space:]]*api_token:/ {
            line = $0
            sub(/^[[:space:]]*api_token:[[:space:]]*/, "", line)
            gsub(/^"|"$/, "", line)
            if (line != "" && substr(line, 1, 7) != "sha256:") {
                print NR
                exit
            }
        }
    ' "$CONFIG")
    if [ -n "$legacy_line" ]; then
        deny "legacy plaintext api_token: in .tissue/config.yml (line $legacy_line) — run 'tissue token rotate' to migrate to a SHA-256 hash-only tokens: entry before exposure"
    else
        ok "no legacy plaintext api_token: in .tissue/config.yml"
    fi
fi

# (b) gitignore coverage for every secret store and tmp files.
if [ -f "$GITIGNORE" ]; then
    for entry in '.tissue/secrets.yml' '.tissue/accounts.yml' '.tissue/sessions.yml' '**/*.tmp'; do
        if grep -qxF -- "$entry" "$GITIGNORE"; then
            ok ".gitignore covers $entry"
        else
            deny ".gitignore lacks '$entry' — add it so secrets/tmp files are never committed"
        fi
    done
else
    deny "no .gitignore in $REPO_DIR — add .tissue/secrets.yml, .tissue/accounts.yml, .tissue/sessions.yml, and '**/*.tmp'"
fi

tracked=$(git -C "$REPO_DIR" ls-files -- .tissue/secrets.yml .tissue/accounts.yml .tissue/sessions.yml 2>/dev/null || true)
if [ -n "$tracked" ]; then
    deny "secret files are already git-tracked: $tracked — remove them from the index and history before exposure"
fi

# (c) accounts.yml (#276): password entries must be argon2id hashes.
if [ -f "$ACCOUNTS" ]; then
    bad_line=$(awk '
        /^[[:space:]]*password:/ {
            line = $0
            sub(/^[[:space:]]*password:[[:space:]]*/, "", line)
            gsub(/^"|"$/, "", line)
            if (line != "" && index(line, "$argon2id$") != 1) {
                print NR
                exit
            }
        }
    ' "$ACCOUNTS")
    if [ -n "$bad_line" ]; then
        deny ".tissue/accounts.yml has a non-argon2id password entry (line $bad_line) — accounts must be argon2id-hashed before exposure (#276)"
    else
        ok "all accounts.yml password entries are argon2id hashes"
    fi
fi

if [ "$fail" -ne 0 ]; then
    echo "preflight: NOT safe to expose — fix the DENY lines above" >&2
    exit 1
fi

echo "preflight: OK — repo may be exposed (#277)"
exit 0
