#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  printf 'usage: %s <repo-dir>\n' "$0" >&2
  exit 2
fi

repo_dir=$1
config="$repo_dir/.tissue/config.yml"
gitignore="$repo_dir/.gitignore"
accounts="$repo_dir/.tissue/accounts.yml"

if [ ! -d "$repo_dir" ]; then
  printf 'error: repo dir not found: %s\n' "$repo_dir" >&2
  printf 'remediation: pass the issue repo containing .tissue/config.yml.\n' >&2
  exit 2
fi
if [ ! -f "$config" ]; then
  printf 'error: tissue config not found: %s\n' "$config" >&2
  printf 'remediation: pass an initialized issue repo containing .tissue/config.yml.\n' >&2
  exit 2
fi

status=0

if ! legacy_scan=$(awk '
  {
    line = $0
    sub(/^[[:space:]]*/, "", line)
    if (line !~ /^(api_token|legacy_plaintext_token):/) next
    value = line
    sub(/^[^:]*:[[:space:]]*/, "", value)
    gsub(/[[:space:]]*$/, "", value)
    if (value != "") found = 1
  }
  END { print(found ? "yes" : "no") }
' "$config"); then
  printf 'error: could not scan %s; fix read permissions and rerun.\n' "$config" >&2
  exit 2
fi
if [ "$legacy_scan" = "yes" ]; then
  printf 'error: legacy plaintext token material found in %s\n' "$config" >&2
  printf 'remediation: run tissue token rotate to migrate to SHA-256 tokens: entries and remove the legacy line; rotate any token already committed to history.\n' >&2
  status=1
fi

if [ ! -f "$gitignore" ]; then
  printf 'error: required gitignore file not found: %s\n' "$gitignore" >&2
  printf 'remediation: create .gitignore with .tissue/secrets.yml and **/*.tmp on separate lines.\n' >&2
  status=1
else
  for entry in '.tissue/secrets.yml' '**/*.tmp'; do
    if ! grep -qxF -- "$entry" "$gitignore"; then
      printf 'error: %s lacks required entry: %s\n' "$gitignore" "$entry" >&2
      printf 'remediation: add %s on its own line to %s.\n' "$entry" "$gitignore" >&2
      status=1
    fi
  done
fi

if [ -f "$accounts" ]; then
  if ! account_scan=$(awk '
    {
      line = $0
      sub(/^[[:space:]]*/, "", line)
      if (line ~ /^#/) next
      sub(/^-[[:space:]]*/, "", line)
      lower = tolower(line)
      if (lower !~ /^[a-z_][a-z0-9_-]*[[:space:]]*:/) next
      key = lower
      sub(/[[:space:]]*:.*/, "", key)
      if (key !~ /(pass|hash|secret)/) next
      value = line
      sub(/^[^:]*:[[:space:]]*/, "", value)
      gsub(/[[:space:]]*$/, "", value)
      if (index(value, "$argon2id$") == 0) found = 1
    }
    END { print(found ? "yes" : "no") }
  ' "$accounts"); then
    printf 'error: could not scan %s; fix read permissions and rerun.\n' "$accounts" >&2
    exit 2
  fi
  if [ "$account_scan" = "yes" ]; then
    printf 'error: non-argon2id account password entry found in %s\n' "$accounts" >&2
    printf 'remediation: recreate or migrate every account password to an argon2id hash with the #276 account CLI before exposure.\n' >&2
    status=1
  fi
fi

if [ "$status" -eq 0 ]; then
  printf 'OK: no legacy plaintext token in %s\n' "$config"
  printf 'OK: required secret and temp paths are gitignored\n'
  if [ -f "$accounts" ]; then
    printf 'OK: account password entries use argon2id\n'
  else
    printf 'OK: no accounts.yml present\n'
  fi
fi

exit "$status"
