//! #1520 through the real daemon binary and the real CLI: `agents.sandbox` is the default and
//! `[agents.project_sandbox]` sets one project's mode, in the owner's file alone. An existing
//! session keeps the mode of its recorded first launch at a wake, a resume, a restart and a
//! restore, whatever its project's mode became, and `session show` says so. A sandboxed
//! session cannot start a session in a project whose agents run unsandboxed, and a session
//! whose recorded mode is missing is never launched again.

mod candidate;
mod real_daemon;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cockpit_client::{ClientError, Connection};
use cockpit_protocol::{
    CheckOutcomeView, Command, DecidedThroughView, ErrorCode, LaunchKindView, Reply,
    RunRequestView, SessionStateView, SessionView,
};
use real_daemon::{
    BUILD_PROFILE_DIR, COMMANDED_PROJECT, Daemon, GENEROUS, Home, cockpit_program, listed,
    new_session, wait_for_state,
};

const REQUIRED_BY_DEFAULT: &str = "[agents]\nsandbox = \"required\"\n";
/// The commanded agent's project is sandboxed; every other project keeps the default.
const COMMANDED_REQUIRED: &str =
    "[agents]\nsandbox = \"off\"\n[agents.project_sandbox]\ncommanded = \"required\"\n";
const COMMANDED_OFF: &str =
    "[agents]\nsandbox = \"required\"\n[agents.project_sandbox]\ncommanded = \"off\"\n";

const SANDBOXED: &str = "sandbox: enforced by torlek-sandbox";
const UNSANDBOXED: &str = "sandbox: NONE";

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What the owner's `torlek ARGUMENTS` printed, once it succeeded.
async fn owner(home: &Home, arguments: &[&str]) -> String {
    let output = home.cockpit(arguments, &[]).await;
    assert!(
        output.status.success(),
        "{arguments:?}: {}{}",
        text(&output.stdout),
        text(&output.stderr)
    );
    text(&output.stdout)
}

/// The evidence's first line: how the session's latest launch ran.
async fn enforcement(home: &Home, session: &str) -> String {
    owner(home, &["session", "sandbox", session])
        .await
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

async fn assert_enforcement(home: &Home, session: &str, expected: &str) {
    let first = enforcement(home, session).await;
    assert!(first.starts_with(expected), "{first}");
}

/// Applies `contents` to the running daemon as the owner does.
async fn reload(home: &Home, contents: &str) -> String {
    home.write_owner_config(contents);
    owner(home, &["config", "reload"]).await
}

/// What `line` printed in the commanded agent of `root`, ending `exit=<code>`.
async fn run_in_agent(home: &Home, root: &Path, line: &str) -> String {
    let number = home.command_agent(root, line);
    home.agent_output(root, number).await
}

/// A daemon under `config` with one session of the commanded agent, which has run a line.
struct Launched {
    home: Home,
    daemon: Daemon,
    client: Connection,
    root: PathBuf,
    session: SessionView,
}

async fn launched_under(config: &str) -> Launched {
    let home = Home::new();
    home.write_owner_config(config);
    let daemon = home.start();
    let client = home.connect().await;
    let (root, _) = home.project(&client, COMMANDED_PROJECT).await;
    let session = new_session(&client, &root).await;
    assert_eq!(run_in_agent(&home, &root, "true").await, "exit=0\n");
    Launched {
        home,
        daemon,
        client,
        root,
        session,
    }
}

/// What a reboot leaves: the daemon killed, then every agent with its tmux server.
fn reboot(home: &Home, daemon: Daemon) {
    daemon.kill();
    let killed = std::process::Command::new("tmux")
        .env_remove("TMUX")
        .arg("-S")
        .arg(home.tmux_socket_of(BUILD_PROFILE_DIR))
        .arg("kill-server")
        .output()
        .unwrap();
    assert!(killed.status.success(), "{}", text(&killed.stderr));
}

async fn session_operation(client: &Connection, command: Command) -> SessionView {
    match client
        .request(command.clone(), Duration::from_secs(60))
        .await
    {
        Ok(Reply::Session { session }) => *session,
        other => panic!("{command:?} answered {other:?}"),
    }
}

/// Launches the session's conversation again in each way the owner can, and by a restore
/// after a reboot, checking each launch ran as `expected`.
async fn assert_every_relaunch_runs(launched: Launched, expected: &str) {
    let Launched {
        home,
        daemon,
        client,
        root,
        session,
    } = launched;
    let id = session.id;
    let of = |id: &str| id.to_owned();

    session_operation(&client, Command::SessionRestart { session: of(&id) }).await;
    assert_enforcement(&home, &id, expected).await;

    session_operation(&client, Command::SessionSleep { session: of(&id) }).await;
    wait_for_state(&client, &id, |state| *state == SessionStateView::Asleep).await;
    session_operation(&client, Command::SessionWake { session: of(&id) }).await;
    assert_enforcement(&home, &id, expected).await;

    session_operation(&client, Command::SessionEnd { session: of(&id) }).await;
    wait_for_state(&client, &id, |state| *state == SessionStateView::Ended).await;
    session_operation(&client, Command::SessionResume { session: of(&id) }).await;
    assert_enforcement(&home, &id, expected).await;

    drop(client);
    reboot(&home, daemon);
    let _daemon = home.start();
    let client = home.connect().await;
    // Restored before the daemon accepts a request.
    let restored = listed(&client, &id).await;
    assert_eq!(restored.state, SessionStateView::Running, "{restored:?}");
    assert_eq!(
        restored.launch.map(|launch| launch.kind),
        Some(LaunchKindView::Restore)
    );
    assert_enforcement(&home, &id, expected).await;
    assert_eq!(restored.conversation, session.conversation);
    assert_eq!(run_in_agent(&home, &root, "true").await, "exit=0\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_projects_with_different_modes_run_side_by_side() {
    let Launched {
        home,
        daemon: _daemon,
        client,
        session,
        ..
    } = launched_under(COMMANDED_REQUIRED).await;
    let (other_root, _) = home.project(&client, "app").await;

    let other = new_session(&client, &other_root).await;

    assert_enforcement(&home, &session.id, SANDBOXED).await;
    assert_enforcement(&home, &other.id, UNSANDBOXED).await;
}

/// The evidence names the setting that decided, not the default it overrides.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_turned_off_under_a_required_default_runs_unsandboxed_and_names_its_key() {
    let launched = launched_under(COMMANDED_OFF).await;

    let first = enforcement(&launched.home, &launched.session.id).await;

    assert!(
        first.starts_with(UNSANDBOXED)
            && first.ends_with("no sandbox: agents.project_sandbox.commanded = \"off\""),
        "{first}"
    );
}

/// A parallel clone is its project's checkout, so it runs in its project's mode.
#[tokio::test(flavor = "multi_thread")]
async fn a_parallel_clone_runs_in_its_projects_mode() {
    let home = Home::new();
    home.write_owner_config(
        "[agents]\nsandbox = \"off\"\n[agents.project_sandbox]\napp = \"required\"\n",
    );
    let _daemon = home.start();
    let client = home.connect().await;
    let (root, _) = home.project(&client, "app").await;

    let clone = session_operation(
        &client,
        Command::SessionNew {
            dir: root.display().to_string(),
            agent: Some("claude".to_owned()),
            prompt: None,
            clone: Some("feature".to_owned()),
            model: None,
            effort: None,
            compaction_threshold: None,
        },
    )
    .await;

    assert_ne!(clone.working_dir, root.display().to_string());
    assert_enforcement(&home, &clone.id, SANDBOXED).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reload_applies_a_projects_mode_to_the_next_session() {
    let home = Home::new();
    let _daemon = home.start();
    let client = home.connect().await;
    let (root, _) = home.project(&client, COMMANDED_PROJECT).await;

    let applied = reload(&home, COMMANDED_REQUIRED).await;
    let sandboxed = new_session(&client, &root).await;
    let removed = reload(&home, "").await;

    assert!(
        applied
            .lines()
            .any(|line| line == "agents.project_sandbox.commanded = \"required\"  # was <unset>"),
        "{applied}"
    );
    assert_enforcement(&home, &sandboxed.id, SANDBOXED).await;
    assert!(
        removed
            .lines()
            .any(|line| line == "agents.project_sandbox.commanded = <unset>  # was \"required\""),
        "{removed}"
    );
}

/// #969's refusal, replaced: its conversation is in the owner's home, where it goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_first_launched_unsandboxed_stays_so_once_its_project_is_required() {
    let launched = launched_under("").await;
    reload(&launched.home, COMMANDED_REQUIRED).await;

    assert_every_relaunch_runs(launched, UNSANDBOXED).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_first_launched_sandboxed_stays_so_once_its_project_is_off() {
    let launched = launched_under(REQUIRED_BY_DEFAULT).await;
    reload(&launched.home, COMMANDED_OFF).await;

    assert_every_relaunch_runs(launched, SANDBOXED).await;
}

/// An unsandboxed agent in a project the owner sandboxed is the exception the owner must see.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_kept_unsandboxed_is_logged_at_its_launch_and_shown_by_session_show() {
    let launched = launched_under("").await;
    let (home, client, id) = (&launched.home, &launched.client, &launched.session.id);
    reload(home, COMMANDED_REQUIRED).await;
    session_operation(
        client,
        Command::SessionRestart {
            session: id.clone(),
        },
    )
    .await;
    let kept = "kept unsandboxed, as its first launch ran; \
                agents.project_sandbox.commanded = \"required\" applies to new sessions";

    let evidence = enforcement(home, id).await;
    let log = home.log_once_it_contains("kept unsandboxed").await;
    session_operation(
        client,
        Command::SessionEnd {
            session: id.clone(),
        },
    )
    .await;
    wait_for_state(client, id, |state| *state == SessionStateView::Ended).await;
    let shown = owner(home, &["session", "show", id]).await;

    assert!(evidence.contains(kept), "{evidence}");
    assert!(
        log.lines()
            .any(|line| line.contains("kept unsandboxed") && line.contains(id.as_str())),
        "{log}"
    );
    assert!(shown.contains(&format!("sandbox: {kept}\n")), "{shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_in_its_projects_mode_shows_no_sandbox_line() {
    let launched = launched_under("").await;
    let (home, client, id) = (&launched.home, &launched.client, &launched.session.id);
    session_operation(
        client,
        Command::SessionEnd {
            session: id.clone(),
        },
    )
    .await;
    wait_for_state(client, id, |state| *state == SessionStateView::Ended).await;

    let shown = owner(home, &["session", "show", id]).await;

    assert!(!shown.contains("sandbox:"), "{shown}");
}

/// Fail closed: with no record of how it first ran, no mode is guessed.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_recorded_mode_is_missing_is_not_launched_again() {
    let Launched {
        home,
        daemon,
        client,
        session,
        ..
    } = launched_under("").await;
    drop(client);
    reboot(&home, daemon);
    {
        let database = cockpit_turso::Database::open(
            &home.state_dir().join("state.db"),
            &cockpit_daemon::MIGRATION_SETS,
        )
        .await
        .unwrap();
        let write = database.write().await.unwrap();
        for statement in [
            "DELETE FROM sandbox_launch_lines",
            "DELETE FROM sandbox_launches",
        ] {
            write.execute(statement, ()).await.unwrap();
        }
        write.commit().await.unwrap();
    }

    let _daemon = home.start();
    let client = home.connect().await;
    let restored = listed(&client, &session.id).await;
    let resumed = client
        .request(
            Command::SessionResume {
                session: session.id.clone(),
            },
            GENEROUS,
        )
        .await;

    assert_eq!(restored.state, SessionStateView::Failed, "{restored:?}");
    let reason = restored.reason.unwrap_or_default();
    assert!(
        reason.contains("no record of whether its first launch ran sandboxed"),
        "{reason}"
    );
    assert!(
        matches!(&resumed, Err(ClientError::Daemon(error)) if error.code == ErrorCode::Conflict),
        "{resumed:?}"
    );
    assert_eq!(restored.launch, session.launch, "never launched again");
}

/// `torlek ARGUMENTS` as the commanded agent runs it.
fn cockpit_line(arguments: &[&str]) -> String {
    std::iter::once(cockpit_program().display().to_string())
        .chain(arguments.iter().map(|argument| (*argument).to_owned()))
        .map(|word| format!("'{word}'"))
        .collect::<Vec<_>>()
        .join(" ")
}

async fn grant_starts(client: &Connection, session: &str, without_confirmation: bool) {
    let granted = client
        .request(
            Command::SessionGrant {
                session: session.to_owned(),
                permission: "start-sessions".to_owned(),
                all_projects: true,
                without_confirmation,
                per_hour: Some(5),
                max_active: Some(5),
            },
            GENEROUS,
        )
        .await;
    assert!(
        matches!(granted, Ok(Reply::CoordinatorGrants { .. })),
        "{granted:?}"
    );
}

async fn session_count(client: &Connection) -> usize {
    match client
        .request(Command::SessionList { ended: true }, GENEROUS)
        .await
    {
        Ok(Reply::Sessions { sessions }) => sessions.len(),
        other => panic!("session-list answered {other:?}"),
    }
}

async fn asked_runs(client: &Connection) -> Vec<RunRequestView> {
    match client.request(Command::ApprovalQueue, GENEROUS).await {
        Ok(Reply::ApprovalQueue { runs, .. }) => runs,
        other => panic!("approval-queue answered {other:?}"),
    }
}

/// Approves as the owner, trying again until the queue's grace against a stray key passed.
async fn approve(owner: &Connection, asked: &RunRequestView) {
    let deadline = Instant::now() + GENEROUS;
    loop {
        let answer = owner
            .request(
                Command::ApprovalApprove {
                    request: asked.id,
                    revision: asked.revision,
                    digest: asked.digest.clone(),
                    through: Some(DecidedThroughView::Tui),
                    always: false,
                },
                GENEROUS,
            )
            .await;
        match answer {
            Ok(Reply::RunRequest { .. }) => return,
            Err(ClientError::Daemon(error))
                if error.code == ErrorCode::Refused && Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            other => panic!("the approval answered {other:?}"),
        }
    }
}

/// The start is refused before the owner is asked, and one that needs no confirmation too.
#[tokio::test(flavor = "multi_thread")]
async fn a_sandboxed_session_may_not_start_one_in_a_project_whose_agents_run_unsandboxed() {
    for without_confirmation in [false, true] {
        let launched = launched_under(COMMANDED_REQUIRED).await;
        let (home, client) = (&launched.home, &launched.client);
        let (other_root, _) = home.project(client, "app").await;
        grant_starts(client, &launched.session.id, without_confirmation).await;

        let printed = run_in_agent(
            home,
            &launched.root,
            &cockpit_line(&[
                "agent",
                "start",
                other_root.to_str().unwrap(),
                "--agent",
                "claude",
            ]),
        )
        .await;

        assert!(printed.ends_with("exit=1\n"), "{printed}");
        assert!(
            printed.contains("runs sandboxed")
                && printed.contains("project app")
                && printed.contains("agents.sandbox = \"off\""),
            "{printed}"
        );
        assert_eq!(session_count(client).await, 1);
        assert_eq!(asked_runs(client).await, []);
    }
}

/// The owner approves a start asked while the project was sandboxed, then turned off: the
/// approval does not carry the session out of the sandbox.
#[tokio::test(flavor = "multi_thread")]
async fn an_approved_start_is_refused_once_its_project_runs_unsandboxed() {
    let launched = launched_under(REQUIRED_BY_DEFAULT).await;
    let (home, client) = (&launched.home, &launched.client);
    let (other_root, _) = home.project(client, "app").await;
    grant_starts(client, &launched.session.id, false).await;
    let started = home.command_agent(
        &launched.root,
        &cockpit_line(&[
            "agent",
            "start",
            other_root.to_str().unwrap(),
            "--agent",
            "claude",
        ]),
    );
    let deadline = Instant::now() + GENEROUS;
    let asked = loop {
        if let Some(asked) = asked_runs(client).await.pop() {
            break asked;
        }
        assert!(Instant::now() < deadline, "the start is asked");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    reload(
        home,
        "[agents]\nsandbox = \"required\"\n[agents.project_sandbox]\napp = \"off\"\n",
    )
    .await;

    approve(client, &asked).await;
    let printed = home.agent_output(&launched.root, started).await;

    assert!(!printed.ends_with("exit=0\n"), "{printed}");
    assert!(
        printed.contains("agents.project_sandbox.app = \"off\""),
        "{printed}"
    );
    assert_eq!(session_count(client).await, 1);
}

/// The rule is about leaving the sandbox: a start in a sandboxed project goes through, and so
/// does an unsandboxed coordinator's.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_leaves_no_sandbox_is_carried_out() {
    for (config, expected) in [
        (REQUIRED_BY_DEFAULT, SANDBOXED),
        ("[agents]\nsandbox = \"off\"\n", UNSANDBOXED),
    ] {
        let launched = launched_under(config).await;
        let (home, client) = (&launched.home, &launched.client);
        let (other_root, _) = home.project(client, "app").await;
        grant_starts(client, &launched.session.id, true).await;

        let printed = run_in_agent(
            home,
            &launched.root,
            &cockpit_line(&[
                "agent",
                "start",
                other_root.to_str().unwrap(),
                "--agent",
                "claude",
            ]),
        )
        .await;

        let started = printed
            .lines()
            .find_map(|line| line.strip_prefix("started session "))
            .unwrap_or_else(|| panic!("{printed}"));
        assert_enforcement(home, started, expected).await;
    }
}

/// A check runs where its project's mode places it, whatever the default is.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_runs_in_its_projects_mode() {
    let home = Home::new();
    home.write_owner_config(&format!(
        "{COMMANDED_REQUIRED}[projects]\ntrusted = [{:?}, {:?}]\n",
        home.path().join("projects/commanded"),
        home.path().join("projects/app")
    ));
    let _daemon = home.start();
    let client = home.connect().await;
    let mut ran = Vec::new();
    for name in [COMMANDED_PROJECT, "app"] {
        let (root, project) = home.project(&client, name).await;
        std::fs::create_dir_all(root.join(".torlek")).unwrap();
        std::fs::write(
            root.join(".torlek/config.toml"),
            "[[checks]]\nname = \"passes\"\ncommand = \"true\"\nenvironment = \"sandbox\"\n",
        )
        .unwrap();

        let receipt = home.run_check(&project, "passes").await;

        assert_eq!(receipt.outcome, CheckOutcomeView::Passed, "{receipt:?}");
        ran.push((
            receipt.ran_environment.unwrap_or_default(),
            receipt.ran_isolation.unwrap_or_default(),
        ));
    }

    assert_eq!(ran[0].0, "sandbox", "{ran:?}");
    assert_eq!(
        ran[1],
        (
            "native".to_owned(),
            "no sandbox: agents.sandbox = \"off\"".to_owned()
        )
    );
}

/// The report's row `name` and the line under it.
fn doctor_row<'report>(report: &'report str, name: &str) -> (&'report str, &'report str) {
    let mut lines = report.lines();
    let row = lines
        .by_ref()
        .find(|line| line.contains(&format!("  {name}: ")))
        .unwrap_or_else(|| panic!("no {name} row in:\n{report}"));
    (row.trim_start(), lines.next().unwrap_or_default())
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_shows_the_default_and_each_exception_and_a_projects_own_mode() {
    let home = Home::new();
    home.write_owner_config(COMMANDED_REQUIRED);
    let _daemon = home.start();
    let client = home.connect().await;
    let (commanded_root, _) = home.project(&client, COMMANDED_PROJECT).await;
    let (app_root, _) = home.project(&client, "app").await;

    let everywhere = owner(&home, &["doctor"]).await;
    let commanded = home
        .cockpit(
            &["doctor", "--project", commanded_root.to_str().unwrap()],
            &[],
        )
        .await;
    let app = home
        .cockpit(&["doctor", "--project", app_root.to_str().unwrap()], &[])
        .await;

    let (default, _) = doctor_row(&everywhere, "sandbox");
    assert!(default.contains("agents run UNSANDBOXED"), "{default}");
    let (exception, _) = doctor_row(&everywhere, "sandbox of commanded");
    assert!(
        exception.starts_with("available") && exception.contains("sandboxed: every new session"),
        "{exception}"
    );
    let commanded = text(&commanded.stdout);
    let (mode, _) = doctor_row(&commanded, "sandbox");
    assert!(mode.contains("sandboxed: every new session"), "{mode}");
    let app = text(&app.stdout);
    let (mode, _) = doctor_row(&app, "sandbox");
    assert!(mode.contains("agents run UNSANDBOXED"), "{mode}");
    assert!(!app.contains("sandbox of commanded"), "{app}");
}

/// A misspelled project would silently keep the default, so doctor blocks on it.
/// The setting alone would tell the owner that nothing runs with their rights any more.
#[tokio::test(flavor = "multi_thread")]
async fn doctor_names_the_sessions_kept_unsandboxed_on_their_projects_line() {
    let launched = launched_under("").await;
    let (home, client, id) = (&launched.home, &launched.client, &launched.session.id);
    let before = owner(home, &["doctor"]).await;
    reload(home, COMMANDED_REQUIRED).await;

    let kept = owner(home, &["doctor"]).await;
    session_operation(
        client,
        Command::SessionEnd {
            session: id.clone(),
        },
    )
    .await;
    wait_for_state(client, id, |state| *state == SessionStateView::Ended).await;
    let after = owner(home, &["doctor"]).await;

    assert!(!before.contains("kept UNSANDBOXED"), "{before}");
    let (default, _) = doctor_row(&kept, "sandbox");
    assert!(!default.contains("kept UNSANDBOXED"), "{default}");
    let (exception, _) = doctor_row(&kept, "sandbox of commanded");
    assert!(
        exception.contains("kept UNSANDBOXED") && exception.contains(id.as_str()),
        "{exception}"
    );
    assert!(!after.contains("kept UNSANDBOXED"), "{after}");
}

/// Its next wake or restore needs the sandboxed sign-in, whatever its project's mode is now.
#[tokio::test(flavor = "multi_thread")]
async fn doctor_checks_the_sandboxed_sign_in_of_a_session_kept_sandboxed() {
    let launched = launched_under(COMMANDED_REQUIRED).await;
    let (home, client, id) = (&launched.home, &launched.client, &launched.session.id);
    let (app_root, _) = home.project(client, "app").await;
    reload(home, "[agents]\nsandbox = \"off\"\n").await;
    let doctor_of = async |root: &Path| {
        let output = home
            .cockpit(&["doctor", "--project", root.to_str().unwrap()], &[])
            .await;
        text(&output.stdout)
    };

    let everywhere = home.cockpit(&["doctor"], &[]).await;
    let commanded = doctor_of(&launched.root).await;
    let app = doctor_of(&app_root).await;
    session_operation(
        client,
        Command::SessionEnd {
            session: id.clone(),
        },
    )
    .await;
    wait_for_state(client, id, |state| *state == SessionStateView::Ended).await;
    let after = doctor_of(&launched.root).await;

    let row = "provider claude sandboxed sign-in";
    let everywhere = text(&everywhere.stdout);
    assert!(everywhere.contains(row), "{everywhere}");
    assert!(commanded.contains(row), "{commanded}");
    assert!(!app.contains(row), "{app}");
    assert!(!after.contains(row), "{after}");
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_names_a_project_sandbox_key_that_names_no_registered_project() {
    let home = Home::new();
    home.write_owner_config("[agents.project_sandbox]\nelsewhere = \"required\"\n");
    let _daemon = home.start();
    let client = home.connect().await;
    home.project(&client, COMMANDED_PROJECT).await;

    let doctor = home.cockpit(&["doctor"], &[]).await;

    let report = text(&doctor.stdout);
    assert_eq!(doctor.status.code(), Some(1), "{report}");
    let (row, next) = doctor_row(&report, "sandbox of elsewhere");
    assert!(
        row.starts_with("missing-prerequisite")
            && row.contains("agents.project_sandbox.elsewhere")
            && row.contains("config.toml:2")
            && row.contains("no registered project"),
        "{row}"
    );
    assert!(next.contains("torlek project list"), "{next}");
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_names_a_projects_mode_the_daemon_has_not_read() {
    let home = Home::new();
    let _daemon = home.start();
    let client = home.connect().await;
    home.project(&client, COMMANDED_PROJECT).await;
    home.write_owner_config(COMMANDED_REQUIRED);

    let doctor = home.cockpit(&["doctor"], &[]).await;

    let report = text(&doctor.stdout);
    assert_eq!(doctor.status.code(), Some(1), "{report}");
    let (row, next) = doctor_row(&report, "sandbox of commanded");
    assert!(
        row.contains("agents.project_sandbox.commanded = \"required\"")
            && row.contains("the running daemon still applies \"off\""),
        "{row}"
    );
    assert!(next.contains("`torlek config reload`"), "{next}");
}

/// `sandbox show` reads the launch a session of that project would get.
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_show_reports_the_projects_mode() {
    let home = Home::new();
    home.write_owner_config(COMMANDED_REQUIRED);
    let _daemon = home.start();
    let client = home.connect().await;
    let (commanded_root, _) = home.project(&client, COMMANDED_PROJECT).await;
    let (app_root, _) = home.project(&client, "app").await;

    let commanded = owner(
        &home,
        &[
            "sandbox",
            "show",
            commanded_root.to_str().unwrap(),
            "--agent",
            "claude",
        ],
    )
    .await;
    let app = owner(
        &home,
        &[
            "sandbox",
            "show",
            app_root.to_str().unwrap(),
            "--agent",
            "claude",
        ],
    )
    .await;

    assert!(
        commanded.lines().any(|line| line.starts_with(SANDBOXED)),
        "{commanded}"
    );
    assert!(
        app.lines().any(|line| line.starts_with(UNSANDBOXED)),
        "{app}"
    );
}
