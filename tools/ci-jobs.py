#!/usr/bin/env python3
"""Print which CI jobs a change set needs, as `job=true|false` lines for $GITHUB_OUTPUT.

Usage: git diff --name-only BASE...HEAD | ci-jobs.py
       ci-jobs.py --all    (a push to main: every job runs)
       the same two with --release first select release.yml's jobs

Patterns follow GitHub's `paths` filters: `*` stays inside one folder, `**` crosses folders.
A path no job claims (rust-toolchain.toml, .cargo/deny.toml, assets/ ...) and an empty change
set run every job: a gap in these lists must show up as extra work, never as skipped checks.
The legacy apps/ suite has no CI job since 2026-10-31 (decided by Theo): it slowed every
greenfield change and leaves at the cutover; `make ci` stays available locally.

`platform` runs the WSL 2 job on a pull request only when it changes a crate it builds:
the crates it tests or run (PLATFORM_ROOTS) and every crate those depend on,
read from the manifests, so no dependency reaches main untested on a platform (#127, #397).
The root manifests, Makefile and ci.yml run it too, and every push to main does.

`--release` prints `release` (every pull request job of release.yml) and `upgrade` (only the
chain up to upgrade-sessions, which upgrade-gate reports, #1459). A path neither claims
selects nothing, unlike above: ci.yml still checks it. An empty change set selects both.
release.yml runs this on Ubuntu 24.04's Python 3.12, which has no `full_match`.
"""

import sys
import tomllib
from pathlib import Path, PurePosixPath

CRATES = Path(__file__).resolve().parents[1] / "crates"

# The crates ci.yml's platform jobs test with `-p`, and those whose programs their tests run:
# the daemon's tests and the TUI's end-to-end harness start `cockpit` and the provider bridges
# (`cockpit-claude-hook`, `cockpit-codex-hook`, `cockpit-codex-session`,
# `cockpit-opencode-bridge`, `torlek-qwen-hook`), and `torlek-sandbox`, which the WSL 2 job's sandbox step runs
# (#433).
PLATFORM_ROOTS = [
    "cockpit-agent-channel",
    "cockpit-cli",
    "cockpit-claude",
    "cockpit-codex",
    "cockpit-daemon",
    "cockpit-opencode",
    "cockpit-processes",
    "cockpit-qwen",
    "cockpit-resource-admission",
    "cockpit-sandbox-launcher",
    "cockpit-tui",
]


def path_dependencies(crate):
    manifest = tomllib.loads((CRATES / crate / "Cargo.toml").read_text())
    tables = [manifest, *manifest.get("target", {}).values()]
    return {
        (CRATES / crate / spec["path"]).resolve().name
        for table in tables
        for section in ("dependencies", "dev-dependencies", "build-dependencies")
        for spec in table.get(section, {}).values()
        if isinstance(spec, dict) and "path" in spec
    }


def platform_crates():
    built, pending = set(), list(PLATFORM_ROOTS)
    while pending:
        crate = pending.pop()
        if crate not in built:
            built.add(crate)
            pending.extend(path_dependencies(crate))
    return built


JOB_PATHS = {
    "greenfield": ["crates/**", "Cargo.toml", "Cargo.lock", "Makefile", ".github/**"],
    "platform": [
        *(f"crates/{crate}/**" for crate in sorted(platform_crates())),
        "Cargo.toml",
        "Cargo.lock",
        "Makefile",
        ".github/workflows/ci.yml",
    ],
    "docs": ["docs/**", "site/**", "**/*.md"],
}

# A change to the release machinery runs every pull request job of release.yml.
RELEASE_FILES = [
    ".github/workflows/release.yml",
    ".github/workflows/prerelease.yml",
    "tools/release.py",
    "tools/tests/test_release.py",
    "tools/tests/test_release_plan.py",
    "cliff.toml",
    "tools/changelog.py",
    "Makefile",
    "tools/release_upgrade.py",
    "tools/tests/test_release_upgrade.py",
    "crates/cockpit-daemon/tests/candidate/mod.rs",
    "crates/cockpit-daemon/tests/common/mod.rs",
    "crates/cockpit-daemon/tests/real_daemon/mod.rs",
    "crates/cockpit-daemon/tests/latency.rs",
    "crates/cockpit-daemon/tests/latency/termination_evidence.rs",
    "crates/cockpit-daemon/tests/protocol.rs",
    "crates/cockpit-daemon/tests/restart_reattach.rs",
    "crates/cockpit-daemon/tests/session_restore_crash.rs",
    "crates/cockpit-turso/tests/migrations.rs",
    "crates/cockpit-claude/tested-versions.txt",
    "crates/cockpit-codex/tested-versions.txt",
    "crates/cockpit-opencode/tested-versions.txt",
    "crates/cockpit-qwen/tested-versions.txt",
    "packaging/aur/ci-install.sh",
    "packaging/aur/render.py",
    "packaging/aur/torlek-bin/PKGBUILD.in",
    "packaging/aur/torlek-bin/PKGBUILD",
    "packaging/aur/torlek-bin/.SRCINFO",
    "packaging/aur/torlek-bin/torlek-bin.install",
    "crates/cockpit-containers/units/torlek-engine-masks.socket",
    "crates/cockpit-containers/units/torlek-engine-masks@.service",
    "tools/tests/test_aur_package.py",
    "tools/tests/fake_systemd_host.py",
    "packaging/windows/ci-analyze.ps1",
    "packaging/windows/ci-install.ps1",
    "packaging/windows/install-in-wsl.sh",
    "packaging/windows/render.py",
    "packaging/windows/scoop/torlek.json.in",
    "packaging/windows/torlek-wsl.ps1",
    "packaging/windows/torlek.ps1",
    "tools/tests/test_windows_package.py",
    "install.sh",
    "packaging/install/ci-install.sh",
    "tools/tests/fake_release_server.py",
    "tools/tests/test_install_script.py",
]

# What else runs the live upgrade: whatever the candidate's programs are built from, so not
# the README and LICENSE packaged beside them. The daemon and CLI depend on almost every crate,
# and a default in any of them can change how a session launches or reattaches (PR #1457, in
# cockpit-config), so there is no list of "launch crates".
UPGRADE_FOLDERS = ("crates/", ".cargo/")
UPGRADE_FILES = [
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    # The gate's own selector and the job evaluator its tests import: plan runs those tests.
    "tools/ci-jobs.py",
    "tools/tests/test_workflow_drafts.py",
]


def release_jobs_for(changed_paths):
    # git quotes a path with unusual characters, which would then match nothing below.
    is_unreadable = not changed_paths or any(path.startswith('"') for path in changed_paths)
    runs_release = is_unreadable or any(path in RELEASE_FILES for path in changed_paths)
    runs_upgrade = runs_release or any(
        path.startswith(UPGRADE_FOLDERS) or path in UPGRADE_FILES for path in changed_paths
    )
    return {"release": runs_release, "upgrade": runs_upgrade}


def jobs_claiming(path):
    return {
        job
        for job, patterns in JOB_PATHS.items()
        if any(PurePosixPath(path).full_match(pattern) for pattern in patterns)
    }


def jobs_for(changed_paths):
    claimed_per_path = [jobs_claiming(path) for path in changed_paths]
    if not changed_paths or any(not claimed for claimed in claimed_per_path):
        return set(JOB_PATHS)
    return set().union(*claimed_per_path)


def main(arguments):
    is_release = arguments[:1] == ["--release"]
    if is_release:
        arguments = arguments[1:]
    if arguments not in ([], ["--all"]):
        print(__doc__, file=sys.stderr)
        return 2
    runs_all = arguments == ["--all"]
    changed_paths = [] if runs_all else [line for line in sys.stdin.read().splitlines() if line]
    if is_release:
        # An empty change set selects every release job, which is what --all asks for.
        selection = release_jobs_for(changed_paths)
    else:
        selected = set(JOB_PATHS) if runs_all else jobs_for(changed_paths)
        selection = {job: job in selected for job in JOB_PATHS}
    for job, runs in selection.items():
        print(f"{job}={'true' if runs else 'false'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
