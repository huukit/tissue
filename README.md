# Tissue

<img src="operations/product-owner/logo.svg" width="140" alt="Tissue logo" align="right" />

**AI makes the mess. Humans keep it clean.**

Tissue is a git-native issue tracker for human–AI software development. It keeps the human decision record small and readable while preserving the agent's detailed working history. Issue and release changes are auditable git commits; no database or hosted service is required.

[![Release](https://img.shields.io/github/v/release/huukit/tissue?display_name=tag&sort=semver)](https://github.com/huukit/tissue/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/huukit/tissue/ci.yml?branch=main)](https://github.com/huukit/tissue/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-GPL--3.0--only-blue)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-1.85%2B-dea584?logo=rust)](src/Cargo.toml)

## Quick start

Install the latest published release binary, then:

```sh
mkdir myproject-issues && cd myproject-issues
tissue init
tissue serve
```

Open <http://127.0.0.1:7323> in your browser.

[Get the binary and verify its SHA-256](#run-it) · [Full walkthrough](docs/getting-started.md)

## The idea

AI agents produce explorations, retries, and verification records at a volume no human should have to read. Conventional trackers either discard that context or bury the human decision beneath it.

Tissue gives each unit of work two connected formats:

```text
myproject-issues/
  .tissue/
    config.yml
    issues/
      IAM-1/
        issue.md        # human format: stable and editorial
        agent.jsonl     # AI format: structured and append-only
    releases/
      v1.2.0/
        release.md
        agent.jsonl
```

- **Human → AI:** sync reconciles the agent stream with an explicit human edit.
- **AI → human:** agents propose changes; humans approve or reject them, and rejections remain recorded as data.

The issue repository is plain git. Syncs, proposals, approvals, and releases are files and commits you own, not rows in a database.

## Highlights

| Capability | Details |
|---|---|
| Git-native storage | One standalone issue repo per project; no database or required server |
| Three interfaces | CLI, REST API, and embedded TypeScript GUI over one Rust core |
| Trusted handoffs | Sync, propose, approve/reject, with rejections preserved |
| Multi-machine work | Rebase-only pull and fast-forward-only push |
| First-class releases | Dual-format release records linked to issues and git tags |
| Single-binary deployment | Static Linux/musl build; systemd timer upgrades the binary with rollback |
| Accounts and exposure | Argon2id accounts, sessions, and optional TLS reverse-proxy exposure |
| Loopback by default | `tissue serve` binds `127.0.0.1`; non-loopback binding needs explicit `--bind` |
| Container image | Minimal `scratch` image with the GUI embedded in the binary |
| Verified releases | Published SHA-256 sidecars and verification before deploy upgrades |

## Architecture

```text
tissue CLI ───────────────► tissue-core ──► plain git issue repo
Browser GUI ──HTTP/JSON──► tissue serve ──► tissue-core ──► the same repo
```

`tissue-core` and `tissue-cli` form the Rust workspace. `serve` embeds the TypeScript GUI, exposes the REST API, and binds to loopback by default; the GUI is a pure API client.

## Security and trust

- **Loopback first:** non-loopback binding requires an explicit flag and warning. Internet exposure is intended to use the TLS reverse proxy and its preflight gate.
- **Human accounts:** argon2id password hashes, hashed server-side sessions, expiring `HttpOnly; Secure; SameSite=Strict` cookies, and CSRF protection on cookie-authenticated writes.
- **Agent authentication:** managed bearer tokens use SHA-256 hash-only storage; secret files are gitignored.
- **Request defences:** login and bearer rate limits, pre-auth body-size caps, security headers, and `Cache-Control: no-store` on API responses.
- **Reviewed:** the [third-party code review](operations/project/reviews/2026-11-05-third-party-code-review.md) and [internet-exposure review and re-audit](operations/project/reviews/2026-12-31-internet-exposure.md) are archived in the repository.

On a fresh repo, reads are tokenless. Once the first account exists, API reads require a session or bearer token; static assets, `/api/meta`, and `/api/me` remain public for login.

## Run it

### Release binary

Download the archive for your platform from [GitHub Releases](https://github.com/huukit/tissue/releases/latest) and verify its published `.sha256` sidecar before installation. On Linux, run this from the download directory:

```sh
sha256sum --check ./*.tar.gz.sha256
```

Linux x86_64 uses a fully static musl binary. macOS and Windows archives are also published. To build from source instead, run `cd src && cargo build --release`.

Human accounts are managed with `tissue account`; agent tokens are issued with `tissue token issue`. See the [CLI reference](docs/cli-reference.md) for authentication and session details.

### Container

Bootstrap the issue repo on the host, then build and run the minimal image on Linux:

```sh
docker build -f Dockerfile -t tissue:poc .
docker run --rm --network host \
  -v /path/to/myproject-issues:/issues tissue:poc \
  serve --port 8080 --repo /issues
```

Open <http://127.0.0.1:8080>. Host networking keeps the default loopback bind reachable without publishing a port. The final image contains only the tissue binary; `init` runs on the host because it needs the git CLI. See the [container guide](docs/container.md).

For a testing machine, [`deploy/`](deploy/README.md) provides a dedicated unprivileged systemd service and an upgrade timer with SHA-256 verification and rollback.

## Status

Working PoC through **v0.1.14**. The exposure-track security fixes and accounts/session work are landed; current work is owner-side box cutover and preparation for the [dogfood switch](https://github.com/huukit/tissue/issues/3). See [product state](operations/product-owner/STATE.md) and the [roadmap](operations/project/ROADMAP.md) for current priorities.

## Documentation

- [Getting started](docs/getting-started.md) — installation, init modes, and first run
- [Workflow](docs/workflow.md) — the daily human/AI loop
- [Agent workflow](docs/agent-workflow.md) — operating the repo as an agent
- [CLI reference](docs/cli-reference.md) — commands, flags, API, accounts, and tokens
- [Container guide](docs/container.md) and [deployment guide](deploy/README.md)
- [Product state](operations/product-owner/STATE.md) and [roadmap](operations/project/ROADMAP.md)

## License

Licensed under [GPL-3.0-only](LICENSE).

*Tissue wipes up the mess; issue is right there inside it. Wipe responsibly.*
