import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from test_workflow_drafts import allows, job_conditions

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/release.yml"
REQUIRED = {
    "plan",
    "draft",
    "gate",
    "install",
    "install-wsl2",
    "compatibility",
    "responsiveness",
    "upgrade",
    "upgrade-wsl2",
    "upgrade-sessions",
}


def command(*arguments):
    return subprocess.run(
        [sys.executable, str(ROOT / "tools/release.py"), *arguments],
        capture_output=True,
        text=True,
        check=False,
    )


def job(name):
    return re.search(rf"\n  {name}:\n((?:    [^\n]*\n|\n)*)", WORKFLOW.read_text())[1]


def release_selection(*arguments, changed_paths=()):
    result = subprocess.run(
        [sys.executable, str(ROOT / "tools/ci-jobs.py"), "--release", *arguments],
        input="".join(f"{path}\n" for path in changed_paths),
        capture_output=True,
        text=True,
        check=True,
    )
    return dict(line.split("=", 1) for line in result.stdout.splitlines())


def needed_jobs(name):
    needs = re.search(r"^    needs: (.*)$", job(name), re.MULTILINE)
    return re.findall(r"[\w-]+", needs[1]) if needs else []


def pull_request_run(selected, failing=(), cancelled=False):
    """Each job's result in a ready pull request's run, from release.yml's `needs` and `if`.
    As in GitHub, a job without a status function runs only after every needed job passed."""
    conditions = job_conditions(WORKFLOW.read_text())
    context = {
        "github.event_name": "pull_request",
        "github.event.pull_request.draft": False,
        "needs.plan.outputs.tag": "",
        **{f"needs.release-changes.outputs.{key}": value for key, value in selected.items()},
    }
    results = {}

    def result_of(name):
        if name not in results:
            needs_passed = all([result_of(needed) == "success" for needed in needed_jobs(name)])
            condition = conditions[name]
            checks_status = "always()" in condition or "cancelled()" in condition
            runs = (needs_passed or checks_status) and allows(condition, context, cancelled)
            ran = "failure" if name in failing else "success"
            results[name] = ran if runs else "skipped"
        return results[name]

    for name in conditions:
        result_of(name)
    return results


def ran(results):
    return {name for name, result in results.items() if result != "skipped"}


def gate_exit_code(results, selected):
    """Runs upgrade-gate's own script, with its `env` filled from the run's results."""
    gate = job("upgrade-gate")
    environment = {"PATH": os.environ["PATH"]}
    for name, needed, field in re.findall(
        r"^          (\w+): \$\{\{ needs\.([\w-]+)\.([\w.]+) \}\}$", gate, re.MULTILINE
    ):
        if field == "result":
            environment[name] = results[needed]
        else:
            environment[name] = selected.get(field.removeprefix("outputs."), "")
    script = re.search(r"\n        run: \|\n((?:          [^\n]*\n?)+)", gate)[1]
    return subprocess.run(
        ["bash", "-eo", "pipefail", "-c", script],
        env=environment,
        capture_output=True,
        check=False,
    ).returncode


# What upgrade-sessions needs to run, and the two jobs that select it and report it.
UPGRADE_CHAIN = {
    "release-changes",
    "plan",
    "build",
    "upgrade-baseline",
    "upgrade-sessions",
    "upgrade-gate",
}


class UpgradeGateTests(unittest.TestCase):
    def test_a_change_outside_the_selection_passes_the_gate_without_running_the_upgrade(self):
        for path in [
            "docs/RELEASING.md",
            "README.md",
            "site/src/components/Search.tsx",
            "apps/cockpit/src/lib.rs",
            ".github/workflows/ci.yml",
        ]:
            with self.subTest(path=path):
                selected = release_selection(changed_paths=[path])
                results = pull_request_run(selected)
                self.assertEqual(ran(results), {"release-changes", "upgrade-gate"})
                self.assertEqual(gate_exit_code(results, selected), 0)

    def test_a_change_to_what_the_candidate_is_built_from_runs_only_the_upgrade_chain(self):
        for path in [
            # PR #1457: the sandbox default broke upgrade-sessions.
            "crates/cockpit-config/src/lib.rs",
            "crates/cockpit-sandbox/src/native.rs",
            "crates/cockpit-sessions/src/model.rs",
            "crates/cockpit-tmux/Cargo.toml",
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo/config.toml",
            "tools/ci-jobs.py",
            "tools/tests/test_workflow_drafts.py",
        ]:
            with self.subTest(path=path):
                selected = release_selection(changed_paths=["docs/README.md", path])
                results = pull_request_run(selected)
                self.assertEqual(ran(results), UPGRADE_CHAIN)
                self.assertEqual(gate_exit_code(results, selected), 0)

    def test_a_release_machinery_change_runs_every_pull_request_job(self):
        results = pull_request_run(release_selection(changed_paths=["tools/release_upgrade.py"]))
        tag_only = {"draft", "gate", "publish", "deb", "publish-apt"}
        self.assertEqual(ran(results), set(job_conditions(WORKFLOW.read_text())) - tag_only)

    def test_the_gate_fails_when_a_selected_upgrade_does_not_pass(self):
        selected = release_selection(changed_paths=["crates/cockpit-daemon/src/serve.rs"])
        for broken in ["plan", "build", "upgrade-baseline", "upgrade-sessions"]:
            with self.subTest(broken=broken):
                results = pull_request_run(selected, failing={broken})
                self.assertNotEqual(gate_exit_code(results, selected), 0)

    def test_cancelling_the_run_fails_the_gate_instead_of_skipping_it(self):
        # GitHub counts a skipped required check as passed.
        selected = release_selection(changed_paths=["crates/cockpit-daemon/src/serve.rs"])
        results = pull_request_run(selected, failing={"upgrade-sessions"}, cancelled=True)
        self.assertEqual(results["upgrade-gate"], "success", "the gate job must run")
        results["upgrade-sessions"] = "cancelled"
        self.assertNotEqual(gate_exit_code(results, selected), 0)

    def test_a_path_git_quotes_selects_every_job(self):
        quoted = '"crates/cockpit-config/src/tab\\there.rs"'
        self.assertEqual(
            release_selection(changed_paths=[quoted]), {"release": "true", "upgrade": "true"}
        )

    def test_the_gate_reports_and_fails_when_the_selection_fails(self):
        results = pull_request_run({}, failing={"release-changes"})
        self.assertEqual(ran(results), {"release-changes", "upgrade-gate"})
        self.assertNotEqual(gate_exit_code(results, {}), 0)

    def test_the_gate_fails_on_a_selection_it_cannot_read(self):
        results = pull_request_run({})
        self.assertNotEqual(gate_exit_code(results, {}), 0)

    def test_every_run_without_a_change_set_selects_every_job(self):
        everything = {"release": "true", "upgrade": "true"}
        self.assertEqual(release_selection("--all"), everything)
        self.assertEqual(release_selection(), everything)

    def test_the_selection_reads_the_pull_request_s_own_diff(self):
        selection = job("release-changes")
        self.assertIn(
            'git diff --name-only --no-renames "$BASE_SHA...HEAD" '
            '| python3 tools/ci-jobs.py --release >> "$GITHUB_OUTPUT"',
            selection,
        )
        self.assertIn('python3 tools/ci-jobs.py --release --all >> "$GITHUB_OUTPUT"', selection)
        self.assertIn("fetch-depth: 0", selection)


class ReleasePlanTests(unittest.TestCase):
    def plan(self, version, channel):
        result = command("release-plan", "--version", version, "--channel", channel)
        self.assertEqual(result.returncode, 0, result.stderr)
        return dict(line.split("=", 1) for line in result.stdout.splitlines())

    def test_alpha1_and_its_dry_runs_schedule_only_linux_archives_and_installs(self):
        for version, channel in [
            ("0.1.0-alpha.1", "alpha"),
            ("0.1.0-alpha.7", "alpha"),
            ("0.1.0-dev.123", "dev"),
        ]:
            with self.subTest(version=version):
                plan = self.plan(version, channel)
                self.assertEqual(json.loads(plan["platforms"]), ["linux-x86_64", "linux-aarch64"])
                for matrix in ("build_matrix", "install_matrix"):
                    entries = json.loads(plan[matrix])["include"]
                    self.assertEqual(
                        [entry["platform"] for entry in entries], ["linux-x86_64", "linux-aarch64"]
                    )
                    self.assertTrue(all(entry["runner"].startswith("ubuntu-") for entry in entries))

    def test_future_beta_definitions_keep_both_macos_slices_without_authorizing_release(self):
        plan = self.plan("0.1.0-beta.1", "beta")
        self.assertEqual(
            json.loads(plan["platforms"]), ["linux-x86_64", "linux-aarch64", "macos-universal"]
        )
        entries = json.loads(plan["install_matrix"])["include"]
        self.assertEqual(
            [entry["runner"] for entry in entries if entry["platform"] == "macos-universal"],
            ["macos-26", "macos-26-intel"],
        )
        result = command("gate-gaps", "beta")
        self.assertEqual(result.returncode, 1)
        self.assertIn("#568", result.stdout)

    def test_alpha1_exception_is_not_applied_to_other_cores_or_mismatched_channels(self):
        for version, channel in [
            ("0.2.0-alpha.1", "alpha"),
            ("0.2.0-dev.1", "dev"),
            ("0.1.0-beta.1", "alpha"),
            ("0.1.0-alpha.1", "dev"),
            ("0.1.0", "stable"),
        ]:
            with self.subTest(version=version, channel=channel):
                result = command("release-plan", "--version", version, "--channel", channel)
                self.assertEqual(result.returncode, 1, result.stderr)

    def test_workflow_uses_the_plan_for_every_platform_consumer(self):
        for name, output in [
            ("build", "build_matrix"),
            ("install", "install_matrix"),
            ("upgrade", "install_matrix"),
        ]:
            with self.subTest(job=name):
                self.assertIn(
                    "matrix: ${{ fromJSON(needs.plan.outputs." + output + ") }}", job(name)
                )
                self.assertNotIn("continue-on-error", job(name))
        self.assertIn("PLATFORMS: ${{ needs.plan.outputs.platforms }}", job("upgrade-baseline"))
        self.assertNotIn(
            "for platform in linux-x86_64 linux-aarch64 macos-universal", job("upgrade-baseline")
        )
        for name in ("install-wsl2", "upgrade-wsl2"):
            self.assertIn("archive-linux-x86_64", job(name))
            self.assertIn("microsoft-standard-WSL2", job(name))
        self.assertIn("release-plan", job("plan"))

    def test_the_actual_plan_step_exports_the_matrices_used_by_downstream_jobs(self):
        script = re.search(r"run: (python3 tools/release.py release-plan[^\n]+)", job("plan"))[1]
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "outputs"
            result = subprocess.run(
                ["bash", "-euo", "pipefail", "-c", script],
                cwd=ROOT,
                env=os.environ
                | {"VERSION": "0.1.0-dev.123", "CHANNEL": "dev", "GITHUB_OUTPUT": str(output)},
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(output.read_text(), result.stdout)
            self.assertEqual(
                dict(line.split("=", 1) for line in result.stdout.splitlines()),
                self.plan("0.1.0-dev.123", "dev"),
            )
        makefile = (ROOT / "Makefile").read_text()
        self.assertIn(
            "-p test_release_plan.py", makefile.split("release-check:", 1)[1].split("\n\n", 1)[0]
        )


class PublishContractTests(unittest.TestCase):
    def verify(self, results, channel="alpha"):
        return command("verify-gates", "--channel", channel, "--results", json.dumps(results))

    def results(self):
        return {name: {"result": "success"} for name in REQUIRED}

    def test_every_required_job_must_succeed_and_cannot_be_skipped_or_absent(self):
        for name in REQUIRED:
            for state in ("skipped", "failure", "cancelled", "missing"):
                with self.subTest(job=name, state=state):
                    results = self.results()
                    if state == "missing":
                        del results[name]
                    else:
                        results[name]["result"] = state
                    result = self.verify(results)
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn(name, result.stderr)

    def test_no_deferred_macos_job_is_a_dependency_of_alpha1_publication(self):
        needs = {
            name.strip() for name in re.search(r"needs: \[([^]]+)\]", job("publish"))[1].split(",")
        }
        self.assertEqual(needs, REQUIRED)
        results = self.results() | {"macos-deferred": {"result": "skipped"}}
        result = self.verify(results)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_beta_cannot_use_alpha1_results_to_bypass_unproven_gates(self):
        result = self.verify(self.results(), "beta")
        self.assertEqual(result.returncode, 1)
        self.assertIn("#568", result.stderr)

    def test_malformed_job_results_are_refused(self):
        for encoded in ("not JSON", "null", "[]", '{"install":true}'):
            with self.subTest(encoded=encoded):
                result = command("verify-gates", "--channel", "alpha", "--results", encoded)
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertNotIn("Traceback", result.stderr)

    def test_the_actual_publish_step_refuses_failed_gates_before_github(self):
        body = job("publish")
        self.assertIn("NEEDS_JSON: ${{ toJSON(needs) }}", body)
        script = re.search(r"run: (python3 tools/release.py verify-gates[^\n]+)", body)[1]
        for state in ("success", "skipped"):
            with self.subTest(state=state):
                results = self.results()
                results["install-wsl2"]["result"] = state
                result = subprocess.run(
                    ["bash", "-euc", script],
                    cwd=ROOT,
                    env=os.environ | {"CHANNEL": "alpha", "NEEDS_JSON": json.dumps(results)},
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(result.returncode, 0 if state == "success" else 1, result.stderr)
        self.assertNotIn("always()", body)
        self.assertNotIn("continue-on-error", body)
        self.assertLess(body.index("verify-gates"), body.index("gh release edit"))


if __name__ == "__main__":
    unittest.main()
