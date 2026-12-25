//! The parts of an upgrade that need no process: waiting for a daemon, reading `SHA256SUMS`
//! and the commands an owner recovers with. `tests/upgrade.rs` drives the whole.

use std::path::Path;
use std::time::Duration;

use cockpit_protocol::{SchemaOwnerView, VersionReportView};

use super::{Asked, listed_checksum, shell_word, wait_for_begin, wait_for_release};

const NEW: &str = "0.1.0-alpha.4";

fn report(release: &str, applied: u32, known: u32) -> Asked {
    Asked::Report(Box::new(VersionReportView {
        release: release.to_owned(),
        source_revision: None,
        instruction_manifest: "m".to_owned(),
        protocol_versions: vec![1],
        schema: vec![SchemaOwnerView {
            owner: "sessions".to_owned(),
            applied,
            known,
        }],
        sessions: Vec::new(),
    }))
}

/// Waits for `NEW` with no pause, taking one of `answers` per question.
fn wait(deadline: Duration, answers: Vec<Asked>) -> Result<(), String> {
    let mut answers = answers.into_iter();
    wait_for_release(NEW, deadline, Duration::ZERO, || {
        answers.next().expect("asked no more than the script")
    })
}

#[test]
fn a_daemon_that_starts_slowly_is_waited_for() {
    let not_yet = || Asked::NotYet("connection refused".to_owned());

    let waited = wait(
        Duration::from_secs(60),
        vec![not_yet(), not_yet(), report(NEW, 3, 3)],
    );

    assert_eq!(waited, Ok(()));
}

#[test]
fn a_daemon_that_never_answers_fails_at_the_deadline() {
    let waited = wait(
        Duration::ZERO,
        vec![Asked::NotYet("connection refused".to_owned())],
    );

    let problem = waited.unwrap_err();
    assert!(problem.contains("did not answer"), "{problem}");
    assert!(problem.contains("connection refused"), "{problem}");
}

#[test]
fn a_daemon_that_gave_up_is_not_waited_for() {
    let problem = wait(Duration::from_secs(60), vec![Asked::GaveUp]).unwrap_err();

    assert!(problem.contains("does not stay up"), "{problem}");
}

#[test]
fn a_daemon_with_a_schema_it_does_not_know_is_refused() {
    let problem = wait(Duration::from_secs(60), vec![report(NEW, 4, 3)]).unwrap_err();

    assert!(problem.contains("schema"), "{problem}");
}

#[test]
fn a_daemon_of_another_release_is_refused() {
    let problem = wait(Duration::from_secs(60), vec![report("0.1.0-alpha.3", 3, 3)]).unwrap_err();

    assert!(problem.contains("runs 0.1.0-alpha.3"), "{problem}");
}

#[test]
fn a_checksum_counts_only_when_listed_once_with_a_whole_digest() {
    let digest = "a".repeat(64);
    let once = format!("{digest}  install.sh\n{digest}  other.tar.gz\n");
    assert_eq!(listed_checksum(&once, "install.sh"), Ok(digest.as_str()));

    for sums in [
        format!("{digest}  other.tar.gz\n"),
        format!("{digest}  install.sh\n{}  install.sh\n", "b".repeat(64)),
        "abc  install.sh\n".to_owned(),
    ] {
        assert!(listed_checksum(&sums, "install.sh").is_err(), "{sums}");
    }
}

#[test]
fn a_path_in_a_recovery_command_is_one_shell_word() {
    assert_eq!(shell_word(Path::new("/home/a/x-1.db")), "/home/a/x-1.db");
    assert_eq!(
        shell_word(Path::new("/home/a b/it's")),
        "'/home/a b/it'\\''s'"
    );
}

#[test]
fn a_unit_that_never_records_a_step_is_reported_with_where_to_look() {
    let unit = "upgrade-torlek.service";

    let problem = wait_for_begin(unit, Duration::ZERO, Duration::ZERO, || Ok(false)).unwrap_err();

    for command in ["journalctl --user -u", "systemctl --user stop"] {
        assert!(problem.contains(&format!("{command} {unit}")), "{problem}");
    }
}

#[test]
fn a_unit_that_is_slow_to_begin_is_waited_for() {
    let mut answers = [false, false, true].into_iter();

    let begun = wait_for_begin("unit", Duration::from_secs(60), Duration::ZERO, || {
        Ok(answers.next().expect("asked no more than the script"))
    });

    assert_eq!(begun, Ok(()));
}
