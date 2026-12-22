//! The versions and the newer release end to end (#1497): an installed bundle's `torlek tui`,
//! whose column asks `torlek update status`, with a stand-in `curl` for the release list.

use serde_json::json;

use crate::harness::{Cockpit, DaemonKind};

const RELEASE: &str = env!("CARGO_PKG_VERSION");
/// Newer than any release this crate will carry while the test exists.
const NEWER: &str = "99.0.0";

/// A daemon on a fresh home whose installed `torlek` is a bundle of [`RELEASE`], with `NEWER`
/// published; no TUI yet.
fn installed(is_readme_route: bool) -> Cockpit {
    let mut cockpit = Cockpit::start_without_tui(DaemonKind::Product);
    cockpit.install(RELEASE, is_readme_route);
    cockpit.publish(&[NEWER, RELEASE]);
    cockpit
}

#[test]
fn a_newer_release_is_marked_beside_the_installed_version_and_opens_its_notes() {
    let mut cockpit = installed(true);
    cockpit.attach();

    cockpit.wait_for(&format!("torlek {RELEASE} -> {NEWER} available"));
    cockpit.press(&["V"]);
    cockpit.wait_for(&format!("Notes of {NEWER}."));
}

#[test]
fn no_newer_release_shows_the_installed_version_alone() {
    let mut cockpit = installed(true);
    cockpit.publish(&[RELEASE]);
    cockpit.attach();

    let screen = cockpit.wait_for(&format!("torlek {RELEASE}"));

    assert!(cockpit.curl_ran(), "{screen}");
    assert!(!screen.contains("available"), "{screen}");
}

/// The TUI's marker is absent and the release list was never asked: the choice is in the
/// cache the check would refresh tomorrow.
fn assert_no_marker_with(choice: &str, value: serde_json::Value) {
    let mut cockpit = installed(true);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut state = json!({
        "latest": {"version": NEWER, "notes": "cached"},
        "last_attempt_at": now,
    });
    state[choice] = value;
    cockpit.write_update_state(&state);
    cockpit.attach();

    let screen = cockpit.wait_for(&format!("torlek {RELEASE}"));

    assert!(!screen.contains("available"), "{screen}");
    assert!(!cockpit.curl_ran(), "{screen}");
}

#[test]
fn a_postponed_release_is_not_marked() {
    assert_no_marker_with("postponed_until", json!(i64::MAX / 2));
}

#[test]
fn a_skipped_release_is_not_marked() {
    assert_no_marker_with("skipped_version", json!(NEWER));
}

#[test]
fn checks_off_marks_nothing() {
    assert_no_marker_with("automatic_checks", json!(false));
}

/// The column reads the `update.json` that the owner's `torlek update` writes, though the
/// pane inherits the daemon's environment.
#[test]
fn the_owners_state_directory_holds_the_update_choices_the_column_reads() {
    let mut cockpit = installed(true);
    cockpit.owner_uses_state_home("shell-state");
    let off = json!({"automatic_checks": false});
    let directory = cockpit.owner_state_dir();
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("update.json"), off.to_string()).unwrap();
    cockpit.attach();

    let screen = cockpit.wait_for(&format!("torlek {RELEASE}"));

    assert!(!screen.contains("available"), "{screen}");
    assert!(!cockpit.curl_ran(), "{screen}");
}

#[test]
fn another_installation_is_told_to_update_the_way_it_was_installed() {
    let mut cockpit = installed(false);
    cockpit.attach();

    cockpit.wait_for(&format!("{NEWER} available"));
    cockpit.press(&["V"]);
    cockpit.wait_for("update it the way you");
}

#[test]
fn a_release_list_that_never_answers_holds_up_neither_drawing_nor_input() {
    let mut cockpit = installed(true);
    let marker = cockpit.home_marker();
    cockpit.stand_in_curl(&format!(
        "while [ -e '{}' ]; do sleep 0.1; done; exit 28",
        marker.display()
    ));
    cockpit.attach();
    cockpit.wait_for(&format!("TUI {RELEASE}"));

    cockpit.press(&["?"]);

    let screen = cockpit.wait_for("Documentation");
    assert!(cockpit.curl_ran(), "{screen}");
}

#[test]
fn a_tui_left_open_across_an_install_names_both_and_reopens_on_the_installed_one() {
    let mut cockpit = installed(true);
    cockpit.publish(&[RELEASE]);
    cockpit.attach();
    cockpit.wait_for(&format!("torlek {RELEASE}"));

    cockpit.install(NEWER, true);

    cockpit.wait_for(&format!("installed {NEWER}"));
    cockpit.press(&["V"]);
    cockpit.wait_for("press R");
    let old_bundle = format!("torlek-v{RELEASE}-linux-x86_64/bin/torlek-tui");
    assert!(cockpit.column_command_line().contains(&old_bundle));
    cockpit.press(&["R"]);
    cockpit.wait_until("the list is back", |screen| {
        screen.contains("Sessions") && screen.contains(&format!("installed {NEWER}"))
    });
    let new_bundle = format!("torlek-v{NEWER}-linux-x86_64/bin/torlek-tui");
    let command = cockpit.column_command_line();
    assert!(command.contains(&new_bundle), "{command}");
}

#[test]
fn an_upgrade_confirmed_in_the_tui_starts_in_its_own_unit_and_is_followed() {
    let mut cockpit = installed(true);
    cockpit.stand_in_upgrade(&json!({
        "started_at_ms": 1,
        "from": RELEASE, "to": NEWER, "state": "failed", "step": "download",
        "doing": "downloading the release's installer", "problem": "no network",
        "recovery": [],
    }));
    cockpit.attach();
    cockpit.wait_for("U upgrade");

    cockpit.press(&["U"]);
    cockpit.wait_for("y to confirm");
    assert_eq!(cockpit.units_started(), "");
    cockpit.press(&["y"]);

    cockpit.wait_for("no network");
    let started = cockpit.units_started();
    assert!(
        started
            .trim_end()
            .ends_with(&format!("--profile dev upgrade --foreground {NEWER}")),
        "{started}"
    );
}
