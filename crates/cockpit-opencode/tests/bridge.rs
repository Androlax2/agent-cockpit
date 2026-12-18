//! The in-sandbox bridge, run as the plugin runs it: the event on standard input, the
//! `cockpit` program as its argument. A fake `cockpit` records what it was asked.

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct FakeCockpit {
    dir: tempfile::TempDir,
}

impl FakeCockpit {
    /// A `cockpit` that records its arguments and launch token, then exits with `status`.
    fn exiting_with(status: i32) -> FakeCockpit {
        let dir = tempfile::tempdir().unwrap();
        common::script(
            dir.path(),
            "cockpit",
            &format!(
                "printf '%s\\n' \"$@\" > \"$(dirname \"$0\")/arguments\"\n\
                 printf '%s' \"$TORLEK_LAUNCH_TOKEN\" > \"$(dirname \"$0\")/token\"\n\
                 echo 'reported for session s000000000001'\nexit {status}"
            ),
        );
        FakeCockpit { dir }
    }

    /// A `cockpit` whose report never ends, as on a stalled agent socket.
    fn never_ending() -> FakeCockpit {
        let dir = tempfile::tempdir().unwrap();
        common::script(dir.path(), "cockpit", "exec sleep 60");
        FakeCockpit { dir }
    }

    fn program(&self) -> PathBuf {
        self.dir.path().join("cockpit")
    }

    /// The arguments it was run with; `None` when it never ran.
    fn arguments(&self) -> Option<Vec<String>> {
        let text = std::fs::read_to_string(self.dir.path().join("arguments")).ok()?;
        Some(text.lines().map(str::to_owned).collect())
    }

    fn token(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("token")).unwrap()
    }
}

fn run_bridge(cockpit: &Path, event: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_torlek-opencode-bridge"))
        .arg(cockpit)
        .env("TORLEK_LAUNCH_TOKEN", "token-1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(event.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn an_ended_turn_reports_its_outcome_through_the_cockpit_program() {
    let cockpit = FakeCockpit::exiting_with(0);

    let output = run_bridge(
        &cockpit.program(),
        &common::fixture("message-assistant-stop"),
    );

    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        cockpit.arguments().unwrap(),
        [
            "agent",
            "report",
            "--state",
            "waiting",
            "--outcome",
            "completed",
            "--context-tokens",
            "1200",
            "--conversation",
            "ses_1c4f2e8a3ffeJ7qkR2mWbXzD0v",
        ]
    );
    assert_eq!(cockpit.token(), "token-1");
}

/// OpenCode shows nothing of a plugin's child, but a bridge that talks would still be noise.
#[test]
fn the_bridge_prints_nothing_on_standard_output() {
    let cockpit = FakeCockpit::exiting_with(0);

    let output = run_bridge(&cockpit.program(), &common::fixture("session-status-busy"));

    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
}

#[test]
fn an_event_that_proves_no_activity_runs_no_report() {
    let cockpit = FakeCockpit::exiting_with(0);

    let output = run_bridge(&cockpit.program(), &common::fixture("tool-running"));

    assert!(output.status.success(), "{output:?}");
    assert_eq!(cockpit.arguments(), None);
}

/// The plugin runs one bridge at a time: a report that never ended would hold back every
/// later event.
#[test]
fn a_report_that_never_ends_is_given_up_on() {
    let cockpit = FakeCockpit::never_ending();
    let started = std::time::Instant::now();

    let output = run_bridge(&cockpit.program(), &common::fixture("session-status-idle"));

    assert_eq!(output.status.code(), Some(1));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("did not end within"),
        "{output:?}"
    );
}

#[test]
fn a_refused_report_exits_1_naming_it() {
    let cockpit = FakeCockpit::exiting_with(3);

    let output = run_bridge(&cockpit.program(), &common::fixture("session-status-idle"));

    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).starts_with("torlek-opencode-bridge: "),
        "{output:?}"
    );
}

#[test]
fn an_event_that_is_not_json_exits_1() {
    let cockpit = FakeCockpit::exiting_with(0);

    let output = run_bridge(&cockpit.program(), "not json");

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(cockpit.arguments(), None);
}

#[test]
fn the_bridge_answers_its_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_torlek-opencode-bridge"))
        .arg("--version")
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        cockpit_opencode::bridge_version_line()
    );
}

#[test]
fn every_captured_native_event_replays_its_recorded_bridge_report() {
    let cockpit = FakeCockpit::exiting_with(0);
    let recorded =
        |name: &str| common::captured(name) + &common::fixture_two(&format!("captured/{name}"));
    let events = recorded("events.jsonl");
    let reports = recorded("reports.jsonl");
    assert_eq!(events.lines().count(), reports.lines().count());
    assert!(!events.is_empty());
    for (event, report) in events.lines().zip(reports.lines()) {
        // Remove the previous report so an event silently dropped by the bridge fails.
        let arguments = cockpit.dir.path().join("arguments");
        if arguments.exists() {
            std::fs::remove_file(arguments).unwrap();
        }
        let output = run_bridge(&cockpit.program(), event);
        assert!(output.status.success(), "{event}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let expected: Vec<String> = serde_json::from_str(report).unwrap();
        assert_eq!(cockpit.arguments(), Some(expected), "{event}");
        assert_eq!(cockpit.token(), "token-1");
    }
}
