//! #967: a failed session is resumed from the list with `c`, confirmed with `y` as a
//! restart is, and a key that cannot work on a session says why and which key does.

mod common;

use std::time::Instant;

use cockpit_protocol::{Command, Reply, SessionStateView, SessionView};
use cockpit_tui::{HELP, Key};
use common::{answer, app_with, press, screen_text, sent, session};

const SESSION: &str = "s00000000000a";

fn session_in(state: SessionStateView, reason: Option<&str>) -> SessionView {
    SessionView {
        state,
        reason: reason.map(str::to_owned),
        ..session(SESSION, 1, 1)
    }
}

fn app_with_failed(now: Instant) -> cockpit_tui::App {
    app_with(
        &["app"],
        vec![session_in(
            SessionStateView::Failed,
            Some("its agent exited with status 1"),
        )],
        now,
    )
}

fn resume() -> Command {
    Command::SessionResume {
        session: SESSION.to_owned(),
    }
}

#[test]
fn c_on_a_failed_session_asks_then_y_sends_the_resume_and_the_session_runs_again() {
    let now = Instant::now();
    let mut app = app_with_failed(now);

    let asked = app.key(Key::Char('c'), now);
    let prompt = screen_text(&app, now);
    let confirmed = app.key(Key::Char('y'), now);
    answer(
        &mut app,
        resume(),
        Reply::Session {
            session: Box::new(session_in(SessionStateView::Running, None)),
        },
        now,
    );
    let after = screen_text(&app, now);

    assert_eq!(asked.used, Some("resume-ask"));
    assert!(asked.send.is_empty());
    assert!(
        prompt.contains(&format!("resume {SESSION}? y to confirm")),
        "{prompt}"
    );
    assert_eq!(confirmed.send, [resume()]);
    assert_eq!(confirmed.used, Some("resume"));
    assert!(app.log().any(|entry| entry.starts_with("resumed ")));
    assert!(!after.contains("y to confirm"), "{after}");
    assert!(after.contains("running"), "{after}");
}

#[test]
fn any_key_but_y_cancels_the_resume() {
    let now = Instant::now();
    let mut app = app_with_failed(now);

    let steps = press(&mut app, &[Key::Char('c'), Key::Char('n')], now);

    assert_eq!(sent(&steps), Vec::<Command>::new());
    assert_eq!(steps[1].used, Some("confirm-cancel"));
}

#[test]
fn r_on_a_failed_session_shows_the_refusal_and_the_resume_key_and_sends_nothing() {
    let now = Instant::now();
    let mut app = app_with_failed(now);

    let step = app.key(Key::Char('r'), now);
    let screen = screen_text(&app, now);

    assert!(step.send.is_empty());
    assert_eq!(step.used, Some("restart-refused"));
    assert!(
        screen.contains(&format!(
            "{SESSION} is failed: cannot restart; c resumes it"
        )),
        "{screen}"
    );
    assert!(!screen.contains("y to confirm"), "{screen}");
}

#[test]
fn r_on_a_failed_session_without_a_conversation_names_the_key_that_ends_it() {
    let now = Instant::now();
    let mut failed = session_in(SessionStateView::Failed, None);
    failed.conversation = None;
    let mut app = app_with(&["app"], vec![failed], now);

    app.key(Key::Char('r'), now);
    let screen = screen_text(&app, now);

    assert!(
        screen.contains("cannot restart; no conversation; x exits it"),
        "{screen}"
    );
}

#[test]
fn r_on_an_asleep_session_names_the_key_that_wakes_it() {
    let now = Instant::now();
    let mut app = app_with(
        &["app"],
        vec![session_in(SessionStateView::Asleep, None)],
        now,
    );

    let step = app.key(Key::Char('r'), now);
    let screen = screen_text(&app, now);

    assert!(step.send.is_empty());
    assert!(
        screen.contains(&format!(
            "{SESSION} is asleep: cannot restart; Enter wakes it"
        )),
        "{screen}"
    );
}

#[test]
fn c_on_a_running_session_says_nothing_is_to_resume_and_names_restart() {
    let now = Instant::now();
    let mut app = app_with(
        &["app"],
        vec![session_in(SessionStateView::Running, None)],
        now,
    );

    let step = app.key(Key::Char('c'), now);
    let screen = screen_text(&app, now);

    assert!(step.send.is_empty());
    assert_eq!(step.used, Some("resume-refused"));
    assert!(
        screen.contains(&format!(
            "{SESSION} is running: nothing to resume; r restarts it"
        )),
        "{screen}"
    );
}

#[test]
fn enter_on_a_failed_session_shows_why_and_the_resume_key() {
    let now = Instant::now();
    let mut app = app_with_failed(now);

    let step = app.key(Key::Enter, now);
    answer(
        &mut app,
        step.send[0].clone(),
        Reply::Session {
            session: Box::new(session_in(
                SessionStateView::Failed,
                Some("its agent exited with status 1"),
            )),
        },
        now,
    );
    let screen = screen_text(&app, now);

    assert!(
        screen.contains(&format!(
            "{SESSION} is failed (c resumes it): its agent exited with status 1"
        )),
        "{screen}"
    );
}

#[test]
fn the_daemons_refusal_of_a_resume_reaches_the_status_line_and_the_log() {
    let now = Instant::now();
    let mut app = app_with_failed(now);
    let refusal = format!(
        "conflict: cannot resume session {SESSION}: it was first launched sandboxed, so its \
         conversation is in the session's own home"
    );
    press(&mut app, &[Key::Char('c'), Key::Char('y')], now);

    app.answer(&resume(), Err(refusal.clone()), now);
    let screen = screen_text(&app, now);

    assert!(
        screen.contains(
            "session-resume: conflict: cannot resume session s00000000000a: it was first"
        ),
        "{screen}"
    );
    assert!(
        app.log()
            .any(|entry| entry == format!("session-resume: {refusal}")),
        "{:?}",
        app.log().collect::<Vec<_>>()
    );
}

#[test]
fn a_resume_that_fails_again_shows_why_and_the_resume_key_not_a_success() {
    let now = Instant::now();
    let mut app = app_with_failed(now);
    press(&mut app, &[Key::Char('c'), Key::Char('y')], now);

    answer(
        &mut app,
        resume(),
        Reply::Session {
            session: Box::new(session_in(
                SessionStateView::Failed,
                Some("its agent exited with status 1"),
            )),
        },
        now,
    );
    let screen = screen_text(&app, now);

    assert!(!app.log().any(|entry| entry.starts_with("resumed ")));
    assert!(
        screen.contains(&format!(
            "{SESSION} is failed (c resumes it): its agent exited with status 1"
        )),
        "{screen}"
    );
}

#[test]
fn the_help_lists_the_resume_key() {
    assert!(HELP.contains("  c                  resume"), "{HELP}");
}

#[test]
fn a_hint_about_one_session_leaves_the_status_line_when_another_is_selected() {
    let now = Instant::now();
    let mut running = session("s00000000000b", 1, 2);
    running.state = SessionStateView::Running;
    let mut app = app_with(
        &["app"],
        vec![
            session_in(
                SessionStateView::Failed,
                Some("its agent exited with status 1"),
            ),
            running,
        ],
        now,
    );
    app.key(Key::Char('r'), now);

    app.key(Key::Char('j'), now);
    let screen = screen_text(&app, now);

    assert_eq!(app.selected(), Some("s00000000000b"));
    assert!(!screen.contains("cannot restart"), "{screen}");
}

#[test]
fn r_and_c_with_nothing_selected_say_so() {
    let now = Instant::now();
    let mut app = app_with(&["app"], Vec::new(), now);

    let steps = press(&mut app, &[Key::Char('r'), Key::Char('c')], now);
    let screen = screen_text(&app, now);

    assert_eq!(sent(&steps), Vec::<Command>::new());
    assert!(screen.contains("no session is selected"), "{screen}");
}
