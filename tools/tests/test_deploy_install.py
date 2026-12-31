#!/usr/bin/env python3
"""Static checks for deploy/install.sh (#132).

The script needs a real systemd box, so CI verifies it statically: syntax,
idempotency guards, migration path, and path defaults matching the units.
"""
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "deploy" / "install.sh"
UNIT = (REPO / "deploy" / "tissue.service").read_text()


def check(cond: bool, msg: str) -> None:
    if not cond:
        print(f"FAIL: {msg}")
        sys.exit(1)
    print(f"ok: {msg}")


def main() -> None:
    check(SCRIPT.is_file(), "deploy/install.sh exists")
    text = SCRIPT.read_text()

    r = subprocess.run(["bash", "-n", str(SCRIPT)], capture_output=True, text=True)
    check(r.returncode == 0, f"bash -n clean ({r.stderr.strip() or 'no output'})")

    check('id "$SERVICE_USER" >/dev/null 2>&1' in text, "user creation is idempotent (guards on existing user)")
    check("useradd --system" in text and "nologin" in text, "creates a system user with nologin shell")
    check('chown -R "$SERVICE_USER:$SERVICE_USER" "$REPO_DIR"' in text,
          "migration path: chown -R existing repo to the service user")
    check(re.search(r"ls -A .*REPO_DIR.*\)\"\]", text) is not None or "already initialized" in text,
          "never re-initializes an existing repo")
    check('install -m 0644 "$SRC_DIR/tissue.service"' in text, "installs unit files")
    check("/etc/sudoers.d/tissue" in text and "0440" in text, "writes narrow sudoers entry for systemctl control")
    check("systemctl enable --now tissue.service" in text and "tissue-upgrade.timer" in text,
          "enables viewer service + upgrade timer")
    check("systemctl is-active tissue.service" in text, "verifies the service is active")
    check("127.0.0.1:7323" in text, "verifies loopback binding")
    check("--from-github" in text, "supports --from-github OWNER/REPO init")
    check('sudo -u "$SERVICE_USER"' in text, "repo init runs as the service user, never root")
    check(text.index("no binary in $BIN_DIR") < text.index("tissue init --dir"),
          "binary is installed BEFORE repo init (init needs the binary; box hit this)")
    check(re.search(r'curl -fsSL "https://api\.github\.com/repos/[^"]*releases/latest" -o ', text) is not None,
          "release JSON is fetched to a file before grep (no curl|grep -m1 EPIPE under pipefail, #130)")
    check(re.search(r"curl[^|]*\|\s*grep -m1", text) is None,
          "no curl|grep -m1 pipeline anywhere in the script")
    check('ln -sfn "$BIN_DIR/tissue" /usr/local/bin/tissue' in text,
          "symlinks /usr/local/bin/tissue to the timer-managed binary (replaces old root install)")

    # defaults must match the literal ExecStart paths in the unit (#129)
    check('TISSUE_REPO_DIR:-/srv/tissue-issues' in text and "--repo /srv/tissue-issues" in UNIT,
          "default repo dir matches tissue.service ExecStart")
    check('TISSUE_BIN_DIR:-/opt/tissue/bin' in text and "/opt/tissue/bin/tissue" in UNIT,
          "default bin dir matches tissue.service ExecStart binary path")

    # --- tissue-upgrade.sh (#271: box stuck on old version) ---
    up = REPO / "deploy" / "tissue-upgrade.sh"
    check(up.is_file(), "deploy/tissue-upgrade.sh exists")
    utext = up.read_text()
    r = subprocess.run(["bash", "-n", str(up)], capture_output=True, text=True)
    check(r.returncode == 0, f"upgrade script bash -n clean ({r.stderr.strip() or 'no output'})")
    check("sudo -n systemctl" in utext and "sysctl()" in utext,
          "#271: systemctl calls go through a sysctl() wrapper using sudo -n when non-root")
    bare = [m for m in re.finditer(r"(?<!sudo )(?<!sysctl )systemctl (restart|stop|start|daemon-reload)", utext)]
    check(not bare, f"#271: all privileged systemctl calls go through sysctl()/sudo (found {len(bare)})")
    check("service_stale()" in utext and "ActiveEnterTimestamp" in utext,
          "#271: currency check also compares service start time vs binary mtime")
    check("daemon-reload" in text, "#271: install.sh sudoers grants daemon-reload for unit refreshes")
    check('grep -qxF "$SUDOERS_RULE" /etc/sudoers.d/tissue' in text,
          "#271: install.sh converges an existing sudoers file to the managed rule")
    check("printf '%s\\n' \"$SUDOERS_RULE\" > /etc/sudoers.d/tissue" in text,
          "#271: sudoers printf keeps its argument on the command line (no SC2183)")
    check("sysctl is-active --quiet" not in utext and utext.count("sysctl is-active tissue.service") >= 2,
          "#271: sudo is-active invocations exactly match the sudoers arguments")
    check('service_action=start' in utext and 'service_action=restart' in utext
          and 'sysctl "$service_action" tissue.service' in utext,
          "#271: stale inactive services are started and active services restarted")

    # --- exposure-preflight.sh (#282: pre-exposure gate for #277) ---
    import shutil
    import tempfile

    pf = REPO / "deploy" / "exposure-preflight.sh"
    check(pf.is_file(), "deploy/exposure-preflight.sh exists")
    r = subprocess.run(["bash", "-n", str(pf)], capture_output=True, text=True)
    check(r.returncode == 0, f"preflight bash -n clean ({r.stderr.strip() or 'no output'})")
    if shutil.which("shellcheck"):
        r = subprocess.run(["shellcheck", str(pf)], capture_output=True, text=True)
        check(r.returncode == 0,
              f"preflight shellcheck clean ({(r.stdout + r.stderr).strip() or 'no output'})")
    else:
        print("ok: shellcheck not installed locally (CI deploy job runs shellcheck deploy/*.sh)")

    def run_preflight(repo_dir: Path) -> subprocess.CompletedProcess:
        return subprocess.run(["bash", str(pf), str(repo_dir)], capture_output=True, text=True)

    with tempfile.TemporaryDirectory() as td:
        repo = Path(td) / "demo"
        (repo / ".tissue").mkdir(parents=True)
        (repo / ".gitignore").write_text(".tissue/secrets.yml\n.tissue/accounts.yml\n.tissue/sessions.yml\n**/*.tmp\n")
        good_config = (
            "project: demo\ntokens:\n  - id: tok-01\n    label: human\n"
            "    sha256: abc123\n    created: now\n"
        )

        # (a) legacy plaintext api_token -> DENY with rotate remediation
        (repo / ".tissue" / "config.yml").write_text('project: demo\napi_token: "plain-secret"\n')
        r = run_preflight(repo)
        check(r.returncode == 1 and "api_token" in r.stderr and "token rotate" in r.stderr,
              "#282: legacy plaintext api_token: denied with 'tissue token rotate' remediation")
        # hash-only tokens: -> OK
        (repo / ".tissue" / "config.yml").write_text(good_config)
        r = run_preflight(repo)
        check(r.returncode == 0, f"#282: hash-only tokens: entries pass ({r.stderr.strip()})")

        # (b) gitignore coverage
        (repo / ".gitignore").write_text("src/target/\n")
        r = run_preflight(repo)
        check(r.returncode == 1 and "secrets.yml" in r.stderr,
              "#282: missing .tissue/secrets.yml gitignore entry denied")
        (repo / ".gitignore").write_text(".tissue/secrets.yml\n")
        r = run_preflight(repo)
        check(r.returncode == 1 and ".tmp" in r.stderr,
              "#282: missing **/*.tmp gitignore entry denied")
        (repo / ".gitignore").write_text(".tissue/secrets.yml\n**/*.tmp\n")
        r = run_preflight(repo)
        check(r.returncode == 1 and "accounts.yml" in r.stderr and "sessions.yml" in r.stderr,
              "#276: missing accounts/sessions gitignore entries denied")
        (repo / ".gitignore").write_text(".tissue/secrets.yml\n.tissue/accounts.yml\n.tissue/sessions.yml\n**/*.tmp\n")

        # (c) accounts.yml (#276): argon2id only
        (repo / ".tissue" / "accounts.yml").write_text(
            "accounts:\n  - user: tuomas\n    password: plainpw\n")
        r = run_preflight(repo)
        check(r.returncode == 1 and "argon2" in r.stderr,
              "#282: non-argon2 accounts.yml password denied")
        (repo / ".tissue" / "accounts.yml").write_text(
            "accounts:\n  - user: tuomas\n    password: $argon2id$v=19$m=65536,t=3,p=4$xyz\n")
        r = run_preflight(repo)
        check(r.returncode == 0, f"#282: argon2id accounts pass ({r.stderr.strip()})")
        (repo / ".tissue" / "accounts.yml").write_text(
            "accounts:\n  - user: tuomas\n    password: $argon2i$v=19$m=65536,t=3,p=4$xyz\n")
        r = run_preflight(repo)
        check(r.returncode == 1 and "argon2id" in r.stderr,
              "#276: argon2i is not accepted as argon2id")
        (repo / ".tissue" / "accounts.yml").unlink()

        tracked_repo = Path(td) / "tracked"
        (tracked_repo / ".tissue").mkdir(parents=True)
        (tracked_repo / ".tissue" / "config.yml").write_text(good_config)
        (tracked_repo / ".gitignore").write_text(
            ".tissue/secrets.yml\n.tissue/accounts.yml\n.tissue/sessions.yml\n**/*.tmp\n")
        (tracked_repo / ".tissue" / "accounts.yml").write_text("accounts: []\n")
        subprocess.run(["git", "init", "--quiet", str(tracked_repo)], check=True)
        subprocess.run(["git", "-C", str(tracked_repo), "add", "-f", ".tissue/accounts.yml"], check=True)
        r = run_preflight(tracked_repo)
        check(r.returncode == 1 and "already git-tracked" in r.stderr,
              "#276: tracked account secret is denied even when gitignore exists")

        # usage / bad dir -> exit 2
        r = subprocess.run(["bash", str(pf), "/nonexistent-dir-xyz"], capture_output=True, text=True)
        check(r.returncode == 2, "#282: preflight exits 2 on a non-directory argument")

    # --- install.sh --expose + Caddy (#277) ---
    check("--expose) EXPOSE_HOST=" in text and "--expose HOSTNAME" in text,
          "#277: install.sh parses --expose HOSTNAME and documents it")
    check('bash "$SRC_DIR/exposure-preflight.sh" "$REPO_DIR"' in text,
          "#277: --expose runs the #282 preflight gate on the repo first")
    check(text.index("exposure-preflight.sh") < text.index("systemctl enable --now caddy.service"),
          "#277: preflight DENY aborts before caddy is enabled")
    check('echo "error: exposure preflight DENIED' in text,
          "#277: preflight failure exits non-zero with remediation")

    caddyfile = REPO / "deploy" / "Caddyfile"
    check(caddyfile.is_file(), "deploy/Caddyfile exists")
    cf = caddyfile.read_text()
    check("__TISSUE_HOST__" in cf and 'sed "s/__TISSUE_HOST__/$EXPOSE_HOST/" "$SRC_DIR/Caddyfile"' in text,
          "#277: Caddyfile is a template, install.sh substitutes the hostname")
    check("reverse_proxy 127.0.0.1:7323" in cf, "#277: Caddy proxies to loopback serve only")
    check("Strict-Transport-Security" in cf and "max-age=31536000" in cf,
          "#277: HSTS header set at the TLS proxy")
    check("X-Content-Type-Options" in cf and "X-Frame-Options" in cf and "Content-Security-Policy" in cf,
          "#277: nosniff/XFO/CSP headers at the proxy")
    check("rate_limit" in cf and "request_body" in cf and "max_size" in cf,
          "#277: proxy rate limit + request body cap configured")

    caddy_unit = REPO / "deploy" / "caddy.service"
    check(caddy_unit.is_file(), "deploy/caddy.service exists")
    cu = caddy_unit.read_text()
    check("/usr/bin/caddy run --config /etc/caddy/Caddyfile" in cu and "WantedBy=multi-user.target" in cu,
          "#277: caddy unit runs the proxy from /etc/caddy/Caddyfile")
    check('install -m 0644 "$SRC_DIR/caddy.service" "$UNIT_DIR/caddy.service"' in text,
          "#277: install.sh installs the caddy unit")
    check("systemctl enable --now caddy.service" in text, "#277: caddy service enabled")
    check("ufw allow 443/tcp" in text and "command -v ufw" in text,
          "#277: firewall 443/tcp opened only when ufw is present")
    check("if ! command -v caddy" in text and "caddyserver.com/api/download" in text,
          "#277: caddy binary installed idempotently when missing")
    check("ss -ltn | grep -q ':443 '" in text, "#277: install verifies caddy listens on 443")

    print("ALL DEPLOY-INSTALL TESTS PASSED")


if __name__ == "__main__":
    main()
