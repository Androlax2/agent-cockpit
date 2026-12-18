//! The versions the TUI shows (#1497): the installed release at all times, the running TUI
//! and daemon named when they differ, the sessions on an older bundle, and the newer release.
//! The installed `torlek` answers `torlek update status`; the daemon answers
//! `version-report`.

mod common;

use std::time::Instant;

use cockpit_protocol::{
    Command, LaunchBundleView, Reply, SessionBundleView, SessionStateView, VersionReportView,
};
use cockpit_tui::{App, Key};
use common::{press, screen, sized_screen};

const OLD: &str = "0.1.0-alpha.9";
const NEW: &str = "0.1.0-alpha.10";

/// What `torlek update status` prints for an installation of `installed`.
fn status(installed: &str) -> String {
    serde_json::json!({
        "installed": installed,
        "offer": null,
        "route": null,
        "problem": null,
    })
    .to_string()
}

fn status_offering(installed: &str, offered: &str, notes: &str) -> String {
    serde_json::json!({
        "installed": installed,
        "offer": {
            "version": offered,
            "url": format!("https://github.com/Androlax2/agent-cockpit/releases/tag/v{offered}"),
            "notes": notes,
        },
        "route": null,
        "problem": null,
    })
    .to_string()
}

fn launched_with(release: &str) -> Option<LaunchBundleView> {
    Some(LaunchBundleView {
        release: release.to_owned(),
        instruction_manifest: format!("manifest-{release}"),
    })
}

fn live(session: &str, bundle: Option<LaunchBundleView>) -> SessionBundleView {
    SessionBundleView {
        session: session.to_owned(),
        state: SessionStateView::Running,
        bundle,
    }
}

fn daemon_reports(app: &mut App, release: &str, sessions: Vec<SessionBundleView>) {
    let report = VersionReportView {
        release: release.to_owned(),
        source_revision: None,
        instruction_manifest: format!("manifest-{release}"),
        protocol_versions: vec![1],
        schema: Vec::new(),
        sessions,
    };
    common::answer(
        app,
        Command::VersionReport,
        Reply::VersionReport {
            report: Box::new(report),
        },
        Instant::now(),
    );
}

/// A TUI of release `tui`, told the installed release and the daemon's.
fn app(tui: &str, installed: &str, daemon: &str) -> App {
    let mut app = App::new().with_release(tui);
    app.installed_answered(Ok(status(installed)));
    daemon_reports(&mut app, daemon, Vec::new());
    app
}

fn offered() -> App {
    let mut app = app(OLD, OLD, OLD);
    app.installed_answered(Ok(status_offering(
        OLD,
        NEW,
        "Fixes the approval pane.\nKnown gaps: none.",
    )));
    app
}

fn footer(app: &App) -> String {
    screen(app, Instant::now(), 120).pop().unwrap()
}

fn text(app: &App) -> String {
    screen(app, Instant::now(), 120).join("\n")
}

fn open_details(app: &mut App) -> String {
    press(app, &[Key::Char('V')], Instant::now());
    text(app)
}

#[test]
fn the_installed_version_alone_shows_when_every_part_runs_it() {
    let app = app(OLD, OLD, OLD);

    assert_eq!(footer(&app), format!("torlek {OLD}"));
}

#[test]
fn the_version_stays_on_screen_in_every_view() {
    let views = [
        Key::Char('?'),
        Key::Char('L'),
        Key::Char('P'),
        Key::Char('T'),
        Key::Char('N'),
        Key::Char('B'),
        Key::Char('b'),
        Key::Char('F'),
        Key::Char('V'),
    ];
    for view in views {
        let mut app = app(OLD, OLD, OLD);
        press(&mut app, &[view], Instant::now());

        assert!(footer(&app).contains(OLD), "{view:?}: {}", text(&app));
    }
}

#[test]
fn the_version_stays_on_screen_on_the_phone() {
    let mut app = app(OLD, OLD, OLD);
    common::answer(
        &mut app,
        Command::ManagerFit {
            session_open: false,
        },
        Reply::ManagerFitted { phone: true },
        Instant::now(),
    );
    assert!(app.is_phone_view());

    let screen = sized_screen(&app, Instant::now(), 40, 20);

    assert_eq!(screen.last().unwrap(), &format!("torlek {OLD}"));
}

#[test]
fn a_daemon_older_than_installed_is_named_and_says_to_restart_it() {
    let mut app = app(NEW, NEW, OLD);

    let footer = footer(&app);
    assert!(
        footer.starts_with(&format!("installed {NEW} · TUI {NEW} · daemon {OLD}")),
        "{footer}"
    );
    let details = open_details(&mut app);
    assert!(details.contains("torlek daemon install"), "{details}");
    assert!(!details.contains("press R"), "{details}");
}

#[test]
fn a_tui_older_than_installed_is_named_and_reopens_on_the_installed_one() {
    let mut app = app(OLD, NEW, NEW);

    let footer = footer(&app);
    assert!(
        footer.starts_with(&format!("installed {NEW} · TUI {OLD} · daemon {NEW}")),
        "{footer}"
    );
    let details = open_details(&mut app);
    assert!(details.contains("press R"), "{details}");
    assert!(!details.contains("torlek daemon install"), "{details}");
    assert!(!app.take_reopen());
    press(&mut app, &[Key::Char('R')], Instant::now());
    assert!(app.take_reopen());
    assert!(!app.take_reopen(), "asked once");
}

#[test]
fn a_tui_that_runs_the_installed_release_is_not_reopened() {
    let mut app = app(NEW, NEW, OLD);

    open_details(&mut app);
    press(&mut app, &[Key::Char('R')], Instant::now());

    assert!(!app.take_reopen());
}

#[test]
fn sessions_on_an_older_bundle_are_listed_and_say_to_restart_them() {
    let mut app = app(NEW, NEW, NEW);
    daemon_reports(
        &mut app,
        NEW,
        vec![
            live("s-old", launched_with(OLD)),
            live("s-new", launched_with(NEW)),
            live("s-unrecorded", None),
        ],
    );

    let footer = footer(&app);
    assert!(footer.contains("2 sessions on an older bundle"), "{footer}");
    let details = open_details(&mut app);
    assert!(
        details.contains(&format!("s-old (running): {OLD}")),
        "{details}"
    );
    assert!(
        details.contains("s-unrecorded (running): bundle not recorded"),
        "{details}"
    );
    assert!(!details.contains("s-new"), "{details}");
    assert!(details.contains("press r to restart"), "{details}");
}

#[test]
fn a_session_on_the_old_daemons_bundle_is_older_than_the_installed_release() {
    let mut app = app(NEW, NEW, OLD);
    daemon_reports(&mut app, OLD, vec![live("s-1", launched_with(OLD))]);

    let details = open_details(&mut app);

    assert!(
        details.contains(&format!("s-1 (running): {OLD}")),
        "{details}"
    );
}

#[test]
fn a_newer_release_is_marked_and_opens_its_notes() {
    let mut app = offered();

    let footer = footer(&app);
    assert!(
        footer.starts_with(&format!("torlek {OLD} -> {NEW} available")),
        "{footer}"
    );
    assert!(footer.contains('V'), "{footer}");
    let details = open_details(&mut app);
    assert!(details.contains("Fixes the approval pane."), "{details}");
    assert!(details.contains("Known gaps: none."), "{details}");
    assert!(
        details.contains(&format!("releases/tag/v{NEW}")),
        "{details}"
    );
    assert!(details.contains("torlek update"), "{details}");
}

#[test]
fn no_newer_release_shows_no_marker() {
    let app = app(OLD, OLD, OLD);

    assert!(!text(&app).contains("available"), "{}", text(&app));
}

#[test]
fn an_offer_taken_back_drops_the_marker() {
    let mut app = offered();

    app.installed_answered(Ok(status(OLD)));

    assert_eq!(footer(&app), format!("torlek {OLD}"));
}

#[test]
fn another_installation_is_told_to_update_the_way_it_was_installed() {
    let mut app = offered();
    let mut answer: serde_json::Value =
        serde_json::from_str(&status_offering(OLD, NEW, "")).unwrap();
    answer["route"] = "not a release archive: update it the way you installed it".into();
    app.installed_answered(Ok(answer.to_string()));

    let details = open_details(&mut app);

    assert!(
        details.contains("update it the way you installed it"),
        "{details}"
    );
}

#[test]
fn long_release_notes_scroll_to_their_end() {
    let mut app = app(OLD, OLD, OLD);
    let notes: Vec<String> = (1..=80).map(|line| format!("note {line}")).collect();
    app.installed_answered(Ok(status_offering(OLD, NEW, &notes.join("\n"))));
    app.set_screen(120, 40);
    let before = open_details(&mut app);
    assert!(!before.contains("note 80"), "{before}");

    press(&mut app, &vec![Key::Char('j'); 200], Instant::now());

    let after = text(&app);
    assert!(after.contains("note 80"), "{after}");
    press(&mut app, &[Key::Char('k')], Instant::now());
    assert!(!text(&app).contains("note 80"), "one row up from the end");
}

#[test]
fn escape_closes_the_details() {
    let mut app = offered();
    open_details(&mut app);

    press(&mut app, &[Key::Esc], Instant::now());

    assert!(text(&app).contains("Sessions"), "{}", text(&app));
}

#[test]
fn an_installed_torlek_that_cannot_answer_is_said_and_keeps_the_tui_version() {
    let mut app = App::new().with_release(OLD);

    app.installed_answered(Err("cannot run torlek: No such file".to_owned()));

    let footer = footer(&app);
    assert!(footer.contains(&format!("TUI {OLD}")), "{footer}");
    assert!(footer.contains("installed unknown"), "{footer}");
    let details = open_details(&mut app);
    assert!(
        details.contains("cannot run torlek: No such file"),
        "{details}"
    );
}

#[test]
fn an_unreadable_update_state_is_said_in_the_details() {
    let mut app = app(OLD, OLD, OLD);
    let mut answer: serde_json::Value = serde_json::from_str(&status(OLD)).unwrap();
    answer["problem"] = "/state/update.json: not JSON".into();
    app.installed_answered(Ok(answer.to_string()));

    let details = open_details(&mut app);

    assert!(
        details.contains("/state/update.json: not JSON"),
        "{details}"
    );
}

#[test]
fn a_newer_torlek_answering_extra_fields_is_still_read() {
    let mut app = App::new().with_release(OLD);
    let mut answer: serde_json::Value = serde_json::from_str(&status(NEW)).unwrap();
    answer["upgrade"] = serde_json::json!({"ready": true});

    app.installed_answered(Ok(answer.to_string()));

    assert!(footer(&app).contains(NEW), "{}", footer(&app));
}

#[test]
fn the_refresh_asks_the_daemon_for_its_versions() {
    assert!(App::refresh_commands().contains(&Command::VersionReport));
}

#[test]
fn a_daemon_from_before_version_reports_is_still_named() {
    let now = Instant::now();
    let mut app = App::new().with_release(NEW);
    app.installed_answered(Ok(status(NEW)));

    let next = app.answer(
        &Command::VersionReport,
        Err("unknown-command: no such command".to_owned()),
        now,
    );

    assert_eq!(next, Some(Command::InstructionCatalog));
    common::answer(
        &mut app,
        Command::InstructionCatalog,
        Reply::InstructionCatalog {
            version: OLD.to_owned(),
            manifest: "m".to_owned(),
            topics: Vec::new(),
        },
        now,
    );
    assert!(
        footer(&app).contains(&format!("daemon {OLD}")),
        "{}",
        footer(&app)
    );
    assert!(!text(&app).contains("unknown-command"), "{}", text(&app));
}

#[test]
fn a_daemon_that_stops_answering_is_no_longer_named_as_running() {
    let now = Instant::now();
    let mut app = app(NEW, NEW, OLD);

    app.answer(
        &Command::VersionReport,
        Err("cannot connect".to_owned()),
        now,
    );

    assert_eq!(footer(&app), format!("torlek {NEW}"));
    let details = open_details(&mut app);
    assert!(details.contains("not answering"), "{details}");
}

#[test]
fn the_daemon_is_named_beside_an_unknown_installed_release_when_it_differs() {
    let mut app = App::new().with_release(NEW);
    app.installed_answered(Err("unknown update argument status".to_owned()));
    daemon_reports(&mut app, OLD, Vec::new());

    assert!(
        footer(&app).contains(&format!("daemon {OLD}")),
        "{}",
        footer(&app)
    );
}
