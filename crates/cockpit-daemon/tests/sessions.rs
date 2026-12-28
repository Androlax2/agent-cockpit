//! Issue #31 at the daemon's socket: every session lifecycle transition through the protocol,
//! against a fake provider that implements only the baseline `cockpit-provider-api`
//! contract, a real state database, real processes and a private tmux server.
//!
//! The daemon runs in this process (as in `overload.rs`) because the fake provider
//! (`cockpit-provider-api`'s `fake` feature) is a test type the binary does not link. Its
//! agent is a shell script that logs each launch, then sleeps until stopped.
#![cfg(target_os = "linux")]

mod candidate;
mod common;

use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cockpit_client::{ClientError, Connection};
use cockpit_daemon::{Capabilities, Daemon, Instance, Limits, Options, Routes, Wiring};
use cockpit_protocol::{
    Command, ErrorCode, ExitStatusView, LaunchKindView, QuestionSource, Reply, SessionReport,
    SessionStateView, SessionView, TaskBudgetView,
};
use cockpit_provider_api::fake::{FakeLaunch as AgentLaunch, FakeProvider};
use cockpit_provider_api::{Capability, ProviderName};
use common::{GENEROUS, is_alive, unix_now};

struct Home {
    dir: tempfile::TempDir,
    /// The state database of the running daemon, for the agent-report fixture.
    database: Mutex<Option<Arc<cockpit_turso::Database>>>,
    /// The running daemon's sessions, for the entry points no protocol command reaches alone.
    sessions: Mutex<Option<Arc<cockpit_sessions::Sessions>>>,
}

#[derive(Clone, Copy)]
struct Variant {
    can_resume: bool,
    /// Why it withholds `resume`, as an adapter whose version's probe found a requirement of it
    /// missing (#1491).
    resume_withheld: Option<&'static str>,
    names_conversation: bool,
    /// The status its agent exits with at once, after printing the line to stderr.
    exits_with: Option<(u8, &'static str)>,
    /// It reports `model` and `effort`, so a start may choose them (#701).
    chooses: bool,
    /// Its bridge reports the agent's activity (the `events` capability).
    reports_events: bool,
    /// Its bridge reports as soon as the harness starts, as Claude Code's `SessionStart`.
    reports_at_launch: bool,
    /// Its agent exits at once and leaves a process of its own running (#406).
    leaves_a_process: bool,
}

const BASELINE: Variant = Variant {
    can_resume: true,
    resume_withheld: None,
    names_conversation: true,
    exits_with: None,
    chooses: false,
    reports_events: false,
    reports_at_launch: false,
    leaves_a_process: false,
};

/// A provider whose bridge reports at launch, so an agent that stays silent after its launch
/// is noticed (#702).
const REPORTING: Variant = Variant {
    reports_events: true,
    reports_at_launch: true,
    ..BASELINE
};

/// A provider whose bridge reports only once a first prompt is submitted, as OpenCode's.
const REPORTING_AFTER_PROMPT: Variant = Variant {
    reports_events: true,
    ..BASELINE
};

/// A provider that resumes but never names the conversation, so a restore cannot reopen it.
const UNNAMED: Variant = Variant {
    names_conversation: false,
    ..BASELINE
};

/// A provider a start may choose the model and effort of.
const CHOOSING: Variant = Variant {
    chooses: true,
    ..BASELINE
};

/// A provider that names its conversations but cannot resume one, so a restart cannot
/// relaunch it.
const NOT_RESUMING: Variant = Variant {
    can_resume: false,
    ..BASELINE
};

/// A provider whose version's probe took `resume` away, as Claude Code 2.1.347's did (#1491).
const WITHHOLDING_RESUME: Variant = Variant {
    resume_withheld: Some("flag --resume in `fake --help` is missing in 9.9.9"),
    ..BASELINE
};

/// A provider whose agent exits while a process it started keeps running, away from its
/// terminal: the session stays running with nobody in it (#406).
const LEAVING_A_PROCESS: Variant = Variant {
    leaves_a_process: true,
    ..BASELINE
};

/// A provider whose agent refuses to start, as a sandbox wrapper that cannot run (#629).
const REFUSING: Variant = Variant {
    exits_with: Some((3, "Error: failed to wrap command: refusing to start")),
    ..BASELINE
};

impl Home {
    fn new() -> Home {
        Home {
            dir: tempfile::tempdir().unwrap(),
            database: Mutex::new(None),
            sessions: Mutex::new(None),
        }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// The owner's environment the daemon reads its configuration from.
    fn environment(&self) -> cockpit_config::Environment {
        cockpit_config::Environment {
            home: Some(self.path().join("home").into()),
            ..cockpit_config::Environment::default()
        }
    }

    fn agent_log(&self) -> PathBuf {
        self.path().join("agent.log")
    }

    /// A program that leaves a process behind: it ignores the hangup its terminal sends when
    /// the agent exits and holds none of the terminal, so tmux sees the pane's process end.
    /// The hangup is ignored before the process starts, which inherits it: set in the
    /// process itself, the agent's exit could come first. The agent exits once
    /// [`Self::leaving_agent_hold`] does not exist, which is at once unless a test made it.
    fn leftover_program(&self) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let program = self.path().join("leave-a-process");
        std::fs::write(
            &program,
            "#!/bin/sh\ntrap '' HUP\nsleep 120 </dev/null >/dev/null 2>&1 &\n\
             while [ -e \"$0.hold\" ]; do sleep 0.05; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    /// The file that, while it exists, keeps the agent of [`LEAVING_A_PROCESS`] running.
    fn leaving_agent_hold(&self) -> PathBuf {
        self.path().join("leave-a-process.hold")
    }

    /// Where the fake provider records the harness trust it is asked to keep (#702).
    fn trust_log(&self) -> PathBuf {
        self.path().join("trust.log")
    }

    /// Puts `root` in the owner's `projects.trusted`.
    fn trust_project(&self, root: &Path) {
        let config = self.path().join("home/.config/torlek");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("config.toml"),
            format!("[projects]\ntrusted = [{:?}]\n", root.to_str().unwrap()),
        )
        .unwrap();
    }

    /// Every launch the fake agent logged, once it has logged `count`. The agent logs from
    /// its own shell after tmux starts it, so a launch the daemon already reported can still
    /// be missing; an agent stopped before it logs never does, so a test waits for a launch
    /// before it stops that agent or restarts the daemon (#231, #235).
    async fn launches(&self, count: usize) -> Vec<AgentLaunch> {
        common::once_logged(count, || self.logged_launches()).await
    }

    /// The `count` launches logged, once no further one came within [`common::SETTLE`]: for
    /// checks that no further launch happened.
    async fn still_logged(&self, count: usize) -> Vec<AgentLaunch> {
        common::still_logged(count, || self.logged_launches()).await
    }

    /// The launches logged so far, without waiting.
    fn logged_launches(&self) -> Vec<AgentLaunch> {
        FakeProvider::launches(&self.agent_log())
    }

    fn wiring(&self, variant: Variant, settings: cockpit_sessions::Settings) -> Wiring {
        let mut provider = FakeProvider::new(ProviderName::new("fake").unwrap(), self.agent_log())
            .keeping_trust(self.trust_log());
        if !variant.can_resume {
            provider = provider.without_resume();
        }
        if let Some(reason) = variant.resume_withheld {
            provider = provider.withholding_resume(reason);
        }
        if !variant.names_conversation {
            provider = provider.unnamed_conversations();
        }
        if let Some((status, line)) = variant.exits_with {
            provider = provider.exiting(status, line);
        }
        if variant.leaves_a_process {
            provider = provider.running(self.leftover_program()).exiting(0, "bye");
        }
        if variant.chooses {
            provider = provider
                .reporting(cockpit_provider_api::Capability::Model)
                .reporting(cockpit_provider_api::Capability::Effort)
                .reporting(cockpit_provider_api::Capability::CompactionThreshold);
        }
        if variant.reports_at_launch {
            provider = provider.reporting_at_launch();
        } else if variant.reports_events {
            provider = provider.reporting(Capability::Events);
        }
        let mut wiring = common::wiring_in(&self.path(), vec![Arc::new(provider)]);
        wiring.sessions = settings;
        wiring.session_tick = Duration::from_millis(100);
        wiring
    }

    /// Starts a daemon on this home's state. A daemon dropped just before releases its
    /// database once its aborted tasks are gone, so the start is retried until then.
    async fn start(&self, variant: Variant, settings: cockpit_sessions::Settings) -> Daemon {
        self.start_wired(|| self.wiring(variant, settings.clone()))
            .await
    }

    /// Starts a daemon whose tmux cannot be run.
    async fn start_without_tmux(&self) -> Daemon {
        self.start_wired(|| {
            let mut wiring = self.wiring(BASELINE, settings());
            wiring.tmux.tmux = self.path().join("no-tmux-here");
            wiring
        })
        .await
    }

    /// Starts a daemon on this home's state with the wiring `wiring` builds, once per try.
    async fn start_wired(&self, wiring: impl Fn() -> Wiring) -> Daemon {
        let deadline = Instant::now() + GENEROUS;
        loop {
            let options = Options {
                runtime_dir: self.path().join("run/cockpit"),
                state_dir: self.path().join("state/cockpit"),
                limits: Limits::default(),
            };
            let started = match Instance::acquire(options) {
                Ok(instance) => {
                    instance
                        .start(wiring(), |capabilities| {
                            self.keep_database(&capabilities);
                            Arc::new(Routes::new(capabilities, self.environment()))
                        })
                        .await
                }
                Err(error) => Err(error),
            };
            match started {
                Ok(daemon) => return daemon,
                Err(_) if Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => panic!("the daemon did not start: {error}"),
            }
        }
    }

    fn keep_database(&self, capabilities: &Capabilities) {
        *self.database.lock().unwrap() = Some(Arc::clone(&capabilities.database));
        *self.sessions.lock().unwrap() = Some(Arc::clone(&capabilities.sessions));
    }

    fn sessions(&self) -> Arc<cockpit_sessions::Sessions> {
        self.sessions.lock().unwrap().clone().unwrap()
    }

    /// Stops `daemon` as a crash would leave things: its agents keep running.
    fn stop(&self, daemon: Daemon) {
        drop(daemon);
        self.database.lock().unwrap().take();
        self.sessions.lock().unwrap().take();
    }

    /// A Git project registered through the daemon, returning its root.
    async fn project(&self, client: &Connection) -> PathBuf {
        let root = self.path().join("projects/app");
        std::fs::create_dir_all(root.join("src")).unwrap();
        git(&root, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(root.join("src/README"), "fixture\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let origin = self.path().join("origin.git");
        git(
            &self.path(),
            &["init", "--quiet", "--bare", origin.to_str().unwrap()],
        );
        git(
            &root,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        request(
            client,
            Command::ProjectAdd {
                path: root.display().to_string(),
                name: None,
            },
        )
        .await
        .unwrap();
        root
    }

    fn tmux_sessions(&self) -> Vec<String> {
        let output = Process::new("tmux")
            .arg("-S")
            .arg(self.path().join("tmux.sock"))
            .args(["list-sessions", "-F", "#{session_name}"])
            .env_remove("TMUX")
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The machine reboots, as far as the agents can tell: the tmux server and every
    /// agent in it are gone.
    fn lose_every_agent(&self) {
        let _ = Process::new("tmux")
            .arg("-S")
            .arg(self.path().join("tmux.sock"))
            .arg("kill-server")
            .env_remove("TMUX")
            .output();
    }

    /// Whether `session` may change its own state: the check the agent channel makes before
    /// it accepts a report.
    async fn may_report(&self, session: &str) -> bool {
        self.may(session, cockpit_authorization::Permission::ChangeState)
            .await
    }

    /// Whether `session` holds `permission` over itself: `run-commands` is the check
    /// `cockpit-approvals` makes before it files an ask.
    async fn may(&self, session: &str, permission: cockpit_authorization::Permission) -> bool {
        let database = self.database.lock().unwrap().clone().unwrap();
        let read = database.read().await.unwrap();
        let session = cockpit_authorization::SessionId::new(session).unwrap();
        let decision = cockpit_authorization::evaluate(
            &read,
            &cockpit_authorization::Actor::Session(session.clone()),
            permission,
            &cockpit_authorization::Scope::Session(session),
        )
        .await
        .unwrap();
        matches!(decision.outcome, cockpit_authorization::Outcome::Allowed(_))
    }

    /// Revokes `session`'s grant of `permission` over itself, as a daemon that never
    /// granted it would have left the session.
    async fn revoke_over_itself(
        &self,
        session: &str,
        permission: cockpit_authorization::Permission,
    ) {
        let database = self.database.lock().unwrap().clone().unwrap();
        let write = database.write().await.unwrap();
        let session = cockpit_authorization::SessionId::new(session).unwrap();
        let itself = cockpit_authorization::Scope::Session(session.clone());
        let grant = cockpit_authorization::active_grants(&write, &session)
            .await
            .unwrap()
            .into_iter()
            .find(|grant| grant.permission == permission && grant.scope == itself)
            .unwrap();
        cockpit_authorization::revoke(&write, grant.id)
            .await
            .unwrap();
        write.commit().await.unwrap();
    }

    /// Asks the owner to run `command` as the agent `launch` would with `cockpit ask run`:
    /// identified by that agent's real process tree and launch token, then filed through
    /// `cockpit-approvals`, as the daemon's agent route does. The agent itself cannot dial
    /// the socket from here: its connection would come from this test process.
    async fn ask_as_agent(&self, launch: &AgentLaunch, command: &str, cwd: &Path) {
        let database = self.database.lock().unwrap().clone().unwrap();
        let write = database.write().await.unwrap();
        let agent = cockpit_agent_channel::identity_of(u32::try_from(launch.pid).unwrap());
        let peer = cockpit_agent_channel::ancestry_of(&agent.unwrap());
        let session = cockpit_agent_channel::identify(&write, &peer, Some(&launch.token))
            .await
            .unwrap();
        cockpit_approvals::ask_run(
            &write,
            &session,
            cockpit_approvals::RunAsk {
                command: command.to_owned(),
                cwd: cwd.to_owned(),
                reason: "the acceptance walk asks".to_owned(),
                project: None,
                reach: cockpit_approvals::Reach::default(),
            },
            unix_now(),
        )
        .await
        .unwrap();
        write.commit().await.unwrap();
    }

    /// Starts a session on a provider that resumes, then restarts the daemon with every agent
    /// gone on one whose probe took `resume` away (#1491). Returns the session's id and the
    /// restarted daemon.
    async fn restore_without_resume(&self) -> (String, Daemon) {
        let daemon = self.start(BASELINE, settings()).await;
        let client = connect(&daemon).await;
        let root = self.project(&client).await;
        let started = new_session(&client, &root, None).await;
        self.launches(1).await;
        drop(client);
        self.stop(daemon);
        self.lose_every_agent();
        (started.id, self.start(WITHHOLDING_RESUME, settings()).await)
    }

    /// Starts a session whose agent names no conversation, then restarts the daemon with
    /// every agent gone, so the session's restore fails. Returns the session's id and the
    /// restarted daemon.
    async fn fail_a_restore(&self) -> (String, Daemon) {
        let daemon = self.start(UNNAMED, settings()).await;
        let client = connect(&daemon).await;
        let root = self.project(&client).await;
        let started = new_session(&client, &root, None).await;
        self.launches(1).await;
        drop(client);
        self.stop(daemon);
        self.lose_every_agent();
        (started.id, self.start(UNNAMED, settings()).await)
    }

    /// Reports `report` as the agent `launch` would, through the agent channel's API with
    /// that agent's real process tree and launch token.
    async fn report_as_agent(&self, launch: &AgentLaunch, state: cockpit_sessions::AgentState) {
        let database = self.database.lock().unwrap().clone().unwrap();
        let write = database.write().await.unwrap();
        let agent = cockpit_agent_channel::identity_of(u32::try_from(launch.pid).unwrap());
        let peer = cockpit_agent_channel::ancestry_of(&agent.unwrap());
        cockpit_sessions::report(
            &write,
            &peer,
            Some(&launch.token),
            cockpit_sessions::Report {
                state: Some(state),
                ..cockpit_sessions::Report::default()
            },
        )
        .await
        .unwrap();
        write.commit().await.unwrap();
    }

    /// Leaves `session` `stopping` toward `to`, as an error or a crash midway through a stop
    /// leaves it.
    async fn leave_stopping(&self, session: &str, to: &str) {
        let database = self.database.lock().unwrap().clone().unwrap();
        let write = database.write().await.unwrap();
        write
            .execute(
                "UPDATE sessions SET state = 'stopping', stopping_to = ?2 WHERE id = ?1",
                [session, to],
            )
            .await
            .unwrap();
        write.commit().await.unwrap();
    }

    /// The state database of a session launched before #61 recorded how.
    async fn forget_sandbox_launches(&self) {
        let database = self.database.lock().unwrap().clone().unwrap();
        let write = database.write().await.unwrap();
        for statement in [
            "DELETE FROM sandbox_launch_lines",
            "DELETE FROM sandbox_launches",
        ] {
            write.execute(statement, ()).await.unwrap();
        }
        write.commit().await.unwrap();
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.lose_every_agent();
    }
}

fn git(dir: &Path, arguments: &[&str]) {
    let output = Process::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Fixture", "-c", "user.email=f@example.com"])
        .args(arguments)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn connect(daemon: &Daemon) -> Connection {
    Connection::open(daemon.socket_path(), GENEROUS)
        .await
        .unwrap()
}

async fn request(client: &Connection, command: Command) -> Result<Reply, ClientError> {
    client.request(command, Duration::from_secs(60)).await
}

async fn session_reply(client: &Connection, command: Command) -> SessionView {
    match request(client, command.clone()).await {
        Ok(Reply::Session { session }) => *session,
        other => panic!("{command:?}: {other:?}"),
    }
}

fn refusal(result: Result<Reply, ClientError>) -> cockpit_protocol::ProtocolError {
    match result {
        Err(ClientError::Daemon(error)) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn refusal_code(result: Result<Reply, ClientError>) -> ErrorCode {
    refusal(result).code
}

async fn new_session(client: &Connection, dir: &Path, prompt: Option<&str>) -> SessionView {
    session_reply(
        client,
        Command::SessionNew {
            dir: dir.display().to_string(),
            agent: Some("fake".to_owned()),
            prompt: prompt.map(str::to_owned),
            clone: None,
            model: None,
            effort: None,
            compaction_threshold: None,
        },
    )
    .await
}

fn new_session_choosing(dir: &Path, model: Option<&str>, effort: Option<&str>) -> Command {
    new_session_choosing_with_threshold(dir, model, effort, None)
}

fn new_session_choosing_with_threshold(
    dir: &Path,
    model: Option<&str>,
    effort: Option<&str>,
    compaction_threshold: Option<&str>,
) -> Command {
    Command::SessionNew {
        dir: dir.display().to_string(),
        agent: Some("fake".to_owned()),
        prompt: None,
        clone: None,
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
        compaction_threshold: compaction_threshold.map(str::to_owned),
    }
}

async fn sessions(client: &Connection, ended: bool) -> Vec<SessionView> {
    match request(client, Command::SessionList { ended }).await {
        Ok(Reply::Sessions { sessions }) => sessions,
        other => panic!("session-list: {other:?}"),
    }
}

async fn wait_for_state(client: &Connection, id: &str, state: SessionStateView) -> SessionView {
    let deadline = Instant::now() + GENEROUS;
    loop {
        let session = sessions(client, true)
            .await
            .into_iter()
            .find(|session| session.id == id)
            .unwrap();
        if session.state == state {
            return session;
        }
        assert!(
            Instant::now() < deadline,
            "session {id} stayed {:?}",
            session.state
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn settings() -> cockpit_sessions::Settings {
    cockpit_sessions::Settings {
        stop: cockpit_processes::Escalation {
            grace: Duration::from_secs(2),
            kill_wait: Duration::from_secs(5),
        },
        ..common::unsandboxed_settings()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_runs_its_agent_in_place_with_its_first_message() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let session = new_session(&client, &root.join("src"), Some("hello")).await;

    assert_eq!(session.state, SessionStateView::Running);
    assert_eq!(session.agent, "fake");
    assert_eq!(session.working_dir, root.join("src").display().to_string());
    assert!(!session.holds_checkout);
    assert_eq!(session.conversation.as_deref(), Some("conversation-1"));
    assert_eq!(session.launch.unwrap().kind, LaunchKindView::Start);
    let launches = home.launches(1).await;
    assert_eq!(
        (launches[0].session.as_str(), launches[0].mode.as_str()),
        (session.id.as_str(), "new")
    );
    assert_eq!(launches[0].message, "hello");
    assert!(is_alive(launches[0].pid));
    assert_eq!(home.tmux_sessions(), [session.id]);
}

/// A provider keeps what its delivery needs there, such as Codex's app-server socket (#407).
#[tokio::test(flavor = "multi_thread")]
async fn a_launch_gives_the_agent_its_sessions_own_private_directory() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let session = new_session(&client, &root, None).await;
    home.launches(1).await;

    let session_dir = home.path().join("run/cockpit/sessions").join(&session.id);
    let mode = std::fs::metadata(&session_dir)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(session_dir.join("agent-was-here").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn ended_session_directory_is_removed_again_by_the_sweep() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;
    session_reply(
        &client,
        Command::SessionEnd {
            session: started.id.clone(),
        },
    )
    .await;
    let dir = home.path().join("run/cockpit/sessions").join(&started.id);
    assert!(!dir.exists());
    std::fs::create_dir(&dir).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while dir.exists() {
        assert!(Instant::now() < deadline, "ended directory was not swept");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_in_a_clone_occupies_a_parallel_clone_on_its_branch() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let session = session_reply(
        &client,
        Command::SessionNew {
            dir: root.display().to_string(),
            agent: None,
            prompt: None,
            clone: Some("feature/x".to_owned()),
            model: None,
            effort: None,
            compaction_threshold: None,
        },
    )
    .await;

    assert_eq!(session.state, SessionStateView::Running);
    assert!(session.holds_checkout);
    let clone = PathBuf::from(&session.working_dir);
    assert_ne!(clone, root);
    let checkouts = match request(&client, Command::CheckoutList { project: None }).await {
        Ok(Reply::Checkouts { checkouts }) => checkouts,
        other => panic!("{other:?}"),
    };
    let occupied = checkouts
        .iter()
        .find(|checkout| checkout.id == session.checkout)
        .unwrap();
    assert_eq!(occupied.occupant.as_deref(), Some(session.id.as_str()));
    assert_eq!(occupied.path, session.working_dir);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_directory_in_no_registered_project_is_refused() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;

    let refused = request(
        &client,
        Command::SessionNew {
            dir: home.path().display().to_string(),
            agent: None,
            prompt: None,
            clone: None,
            model: None,
            effort: None,
            compaction_threshold: None,
        },
    )
    .await;

    assert_eq!(refusal_code(refused), ErrorCode::NotFound);
    home.still_logged(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_stops_the_agent_and_resumes_the_same_conversation_in_place() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;

    let marker = home
        .path()
        .join("run/cockpit/sessions")
        .join(&started.id)
        .join("keep-me");
    std::fs::write(&marker, "kept").unwrap();

    let restarted = session_reply(
        &client,
        Command::SessionRestart {
            session: started.id.clone(),
        },
    )
    .await;

    assert_eq!(restarted.id, started.id);
    assert_eq!(restarted.state, SessionStateView::Running);
    assert_eq!(restarted.launch.unwrap().kind, LaunchKindView::Restart);
    let launches = home.launches(2).await;
    assert_eq!(
        (launches[1].mode.as_str(), launches[1].conversation.as_str()),
        ("resume", "conversation-1")
    );
    assert!(!is_alive(launches[0].pid));
    assert!(is_alive(launches[1].pid));
    assert_ne!(launches[0].token, launches[1].token);
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_model_and_effort_reach_the_first_launch_and_a_restart() {
    let home = Home::new();
    let daemon = home.start(CHOOSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = session_reply(
        &client,
        new_session_choosing(&root, Some("fake-large"), Some("high")),
    )
    .await;
    home.launches(1).await;

    session_reply(
        &client,
        Command::SessionRestart {
            session: started.id.clone(),
        },
    )
    .await;

    let launches = home.launches(2).await;
    assert_eq!(launches[1].mode, "resume");
    assert_eq!(launches[1].conversation, launches[0].conversation);
    for launch in &launches {
        assert_eq!(
            (launch.model.as_deref(), launch.effort.as_deref()),
            (Some("fake-large"), Some("high")),
            "{launch:?}"
        );
    }
}

/// #783: the harness's own compaction threshold is a per-start choice like the model, kept
/// for every launch and shown on the session's view.
#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_compaction_threshold_reaches_every_launch_and_shows_on_the_session() {
    let home = Home::new();
    let daemon = home.start(CHOOSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = session_reply(
        &client,
        new_session_choosing_with_threshold(&root, None, None, Some("200k")),
    )
    .await;
    home.launches(1).await;

    session_reply(
        &client,
        Command::SessionRestart {
            session: started.id.clone(),
        },
    )
    .await;

    assert_eq!(started.compaction_threshold.as_deref(), Some("200k"));
    let shown = sessions(&client, false).await;
    assert_eq!(shown[0].compaction_threshold.as_deref(), Some("200k"));
    for launch in &home.launches(2).await {
        assert_eq!(
            launch.compaction_threshold.as_deref(),
            Some("200k"),
            "{launch:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_without_the_compaction_threshold_capability_refuses_the_start_and_records_nothing()
 {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let refused = refusal(
        request(
            &client,
            new_session_choosing_with_threshold(&root, None, None, Some("200k")),
        )
        .await,
    );

    assert_eq!(refused.code, ErrorCode::Refused);
    assert!(
        refused
            .message
            .contains("it does not report the `compaction-threshold` capability"),
        "{}",
        refused.message
    );
    assert_eq!(sessions(&client, true).await, []);
    home.still_logged(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_without_a_choice_leaves_model_and_effort_to_the_harness() {
    let home = Home::new();
    let daemon = home.start(CHOOSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    new_session(&client, &root, None).await;

    let launch = &home.launches(1).await[0];
    assert_eq!(
        (
            launch.model.as_deref(),
            launch.effort.as_deref(),
            launch.compaction_threshold.as_deref()
        ),
        (None, None, None)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_without_the_model_capability_refuses_the_start_and_records_nothing() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let refused = refusal(request(&client, new_session_choosing(&root, Some("opus"), None)).await);

    assert_eq!(refused.code, ErrorCode::Refused);
    assert!(
        refused
            .message
            .contains("it does not report the `model` capability"),
        "{}",
        refused.message
    );
    assert_eq!(sessions(&client, true).await, []);
    home.still_logged(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_model_is_refused_as_an_invalid_argument() {
    let home = Home::new();
    let daemon = home.start(CHOOSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let refused = refusal(request(&client, new_session_choosing(&root, Some(""), None)).await);

    assert_eq!(
        refused.code,
        ErrorCode::InvalidArgument,
        "{}",
        refused.message
    );
    assert_eq!(sessions(&client, true).await, []);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_effort_the_provider_does_not_know_refuses_the_start_and_records_nothing() {
    let home = Home::new();
    let daemon = home.start(CHOOSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let refused =
        refusal(request(&client, new_session_choosing(&root, None, Some("extreme"))).await);

    assert_eq!(refused.code, ErrorCode::Refused);
    assert!(
        refused
            .message
            .contains("effort \"extreme\" is not one of low, medium, high"),
        "{}",
        refused.message
    );
    assert_eq!(sessions(&client, true).await, []);
    home.still_logged(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sleep_stops_the_agent_and_wake_resumes_its_conversation() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;

    let marker = home
        .path()
        .join("run/cockpit/sessions")
        .join(&started.id)
        .join("keep-me");
    std::fs::write(&marker, "kept").unwrap();

    let asleep = session_reply(
        &client,
        Command::SessionSleep {
            session: started.id.clone(),
        },
    )
    .await;
    assert_eq!(asleep.state, SessionStateView::Asleep);
    assert!(!is_alive(first[0].pid));
    assert!(home.tmux_sessions().is_empty());

    let awake = session_reply(
        &client,
        Command::SessionWake {
            session: started.id.clone(),
        },
    )
    .await;
    assert_eq!(awake.state, SessionStateView::Running);
    assert_eq!(awake.launch.unwrap().kind, LaunchKindView::Wake);
    let launches = home.launches(2).await;
    assert_eq!(
        (launches[1].mode.as_str(), launches[1].conversation.as_str()),
        ("resume", "conversation-1")
    );
    assert_eq!(std::fs::read_to_string(marker).unwrap(), "kept");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_provider_cannot_resume_is_refused_sleep_and_keeps_running() {
    let home = Home::new();
    let variant = Variant {
        can_resume: false,
        ..BASELINE
    };
    let daemon = home.start(variant, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;

    let refused = request(
        &client,
        Command::SessionSleep {
            session: started.id.clone(),
        },
    )
    .await;

    assert_eq!(refusal_code(refused), ErrorCode::Conflict);
    assert!(is_alive(first[0].pid));
}

/// #647: a session whose provider has named no conversation, and whose agent has not
/// reported, has no turn to lose: a restart launches a new conversation in the same session.
#[tokio::test(flavor = "multi_thread")]
async fn restart_of_a_session_without_a_conversation_starts_its_agent_fresh_in_place() {
    let home = Home::new();
    let daemon = home.start(UNNAMED, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;

    let restarted = session_reply(
        &client,
        Command::SessionRestart {
            session: started.id.clone(),
        },
    )
    .await;

    assert_eq!(restarted.id, started.id);
    assert_eq!(restarted.state, SessionStateView::Running);
    assert_eq!(restarted.launch.unwrap().kind, LaunchKindView::Restart);
    let launches = home.launches(2).await;
    assert_eq!(launches[1].mode, "new");
    assert!(!is_alive(launches[0].pid));
    assert!(is_alive(launches[1].pid));
}

/// #647: a restart a daemon crash interrupted follows the same rule on start: a session
/// whose provider named no conversation relaunches fresh, not failed.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_restart_of_a_session_without_a_conversation_starts_it_fresh_on_start() {
    let home = Home::new();
    let daemon = home.start(UNNAMED, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;
    drop(client);
    home.leave_stopping(&started.id, "restart").await;
    home.stop(daemon);

    let daemon = home.start(UNNAMED, settings()).await;
    let client = connect(&daemon).await;

    let restored = sessions(&client, false).await;
    assert_eq!(restored[0].state, SessionStateView::Running, "{restored:?}");
    let launches = home.launches(2).await;
    assert_eq!(launches[1].mode, "new");
    assert!(!is_alive(first[0].pid));
}

/// #647: waking a running session says it is running, whatever its conversation.
#[tokio::test(flavor = "multi_thread")]
async fn waking_a_running_session_without_a_conversation_says_it_is_running() {
    let home = Home::new();
    let daemon = home.start(UNNAMED, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;

    let refused = refusal(
        request(
            &client,
            Command::SessionWake {
                session: started.id.clone(),
            },
        )
        .await,
    );

    assert_eq!(refused.code, ErrorCode::Conflict);
    assert_eq!(
        refused.message,
        format!("session {} is running; cannot wake", started.id)
    );
}

/// #647: sleep of a session whose provider has not named its conversation yet says what it
/// needs: a first turn.
#[tokio::test(flavor = "multi_thread")]
async fn sleep_of_a_session_without_a_conversation_says_it_needs_a_first_turn() {
    let home = Home::new();
    let daemon = home.start(UNNAMED, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;

    let refused = refusal(
        request(
            &client,
            Command::SessionSleep {
                session: started.id.clone(),
            },
        )
        .await,
    );

    assert_eq!(refused.code, ErrorCode::Conflict);
    assert!(
        refused.message.contains("send it a prompt, then retry"),
        "{}",
        refused.message
    );
    assert!(is_alive(first[0].pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn waking_a_running_session_is_refused_as_a_conflict() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;

    let refused = request(
        &client,
        Command::SessionWake {
            session: started.id,
        },
    )
    .await;

    assert_eq!(refusal_code(refused), ErrorCode::Conflict);
    home.still_logged(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_waits_at_its_prompt_past_the_idle_window_is_put_to_sleep() {
    let home = Home::new();
    let idle_at_once = {
        let mut settings = settings();
        settings.owner.idle_sleep_after = Duration::ZERO;
        settings
    };
    let daemon = home.start(BASELINE, idle_at_once).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    // Without a report that it waits, the agent is not ready: passes go by, it runs on.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        sessions(&client, false).await[0].state,
        SessionStateView::Running
    );
    let first = home.launches(1).await;
    home.report_as_agent(&first[0], cockpit_sessions::AgentState::Waiting)
        .await;

    wait_for_state(&client, &started.id, SessionStateView::Asleep).await;
    assert!(!is_alive(first[0].pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_working_agent_is_not_put_to_sleep_however_long_it_works() {
    let home = Home::new();
    let idle_at_once = {
        let mut settings = settings();
        settings.owner.idle_sleep_after = Duration::ZERO;
        settings
    };
    let daemon = home.start(BASELINE, idle_at_once).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    new_session(&client, &root, None).await;

    home.report_as_agent(
        &home.launches(1).await[0],
        cockpit_sessions::AgentState::Working,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(
        sessions(&client, false).await[0].state,
        SessionStateView::Running
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_from_the_previous_launch_does_not_put_the_restarted_agent_to_sleep() {
    let home = Home::new();
    let idle_at_once = {
        let mut settings = settings();
        settings.owner.idle_sleep_after = Duration::ZERO;
        settings
    };
    let daemon = home.start(BASELINE, idle_at_once).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.report_as_agent(
        &home.launches(1).await[0],
        cockpit_sessions::AgentState::Working,
    )
    .await;
    session_reply(
        &client,
        Command::SessionRestart {
            session: started.id.clone(),
        },
    )
    .await;
    // The report is rewritten as waiting, dated before the restart's launch.
    let database = home.database.lock().unwrap().clone().unwrap();
    let write = database.write().await.unwrap();
    write
        .execute(
            "UPDATE session_reports SET state = 'waiting', reported_at = 0",
            (),
        )
        .await
        .unwrap();
    write.commit().await.unwrap();

    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(
        sessions(&client, false).await[0].state,
        SessionStateView::Running
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn end_finishes_a_stop_an_error_left_unfinished() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;
    home.leave_stopping(&started.id, "asleep").await;

    let ended = session_reply(
        &client,
        Command::SessionEnd {
            session: started.id.clone(),
        },
    )
    .await;

    assert_eq!(ended.state, SessionStateView::Ended);
    assert!(!is_alive(first[0].pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_asleep_session_past_the_expiry_ends() {
    let home = Home::new();
    let expire_at_once = {
        let mut settings = settings();
        settings.owner.asleep_expiry = Duration::ZERO;
        settings
    };
    let daemon = home.start(BASELINE, expire_at_once).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    session_reply(
        &client,
        Command::SessionSleep {
            session: started.id.clone(),
        },
    )
    .await;

    let ended = wait_for_state(&client, &started.id, SessionStateView::Ended).await;

    assert!(ended.reason.unwrap().contains("expiry"));
}

/// #816: a pass at startup took the session locks the startup scheduling pass was typing
/// through. Only the periodic pass expires an asleep session, so one past its expiry shows
/// whether a pass ran.
#[tokio::test(flavor = "multi_thread")]
async fn the_periodic_pass_first_runs_one_interval_after_the_daemon_starts() {
    let home = Home::new();
    let hourly_with_expiry_at_once = || {
        let mut settings = settings();
        settings.owner.asleep_expiry = Duration::ZERO;
        let mut wiring = home.wiring(BASELINE, settings);
        wiring.session_tick = Duration::from_secs(3600);
        wiring
    };
    let daemon = home.start_wired(hourly_with_expiry_at_once).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    session_reply(
        &client,
        Command::SessionSleep {
            session: started.id.clone(),
        },
    )
    .await;
    drop(client);
    home.stop(daemon);

    let daemon = home.start_wired(hourly_with_expiry_at_once).await;
    let client = connect(&daemon).await;

    let settled = Instant::now() + common::SETTLE;
    while Instant::now() < settled {
        let listed = sessions(&client, true).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, SessionStateView::Asleep, "{listed:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_exits_ends_its_session_and_resume_reopens_the_conversation() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    Process::new("kill")
        .arg(home.launches(1).await[0].pid.to_string())
        .status()
        .unwrap();
    let ended = wait_for_state(&client, &started.id, SessionStateView::Ended).await;
    assert!(ended.reason.unwrap().contains("exited"));
    assert!(sessions(&client, false).await.is_empty());

    let resumed = session_reply(
        &client,
        Command::SessionResume {
            session: started.id.clone(),
        },
    )
    .await;
    assert_eq!(resumed.state, SessionStateView::Running);
    assert_eq!(resumed.launch.unwrap().kind, LaunchKindView::Resume);
    assert_eq!(home.launches(2).await[1].conversation, "conversation-1");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_exits_at_start_keeps_its_exit_status_and_last_lines() {
    let home = Home::new();
    let daemon = home.start(REFUSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    let failed = wait_for_state(&client, &started.id, SessionStateView::Failed).await;

    let exit = failed.exit.expect("the agent's exit is kept");
    assert_eq!(exit.status, ExitStatusView::Code { code: 3 });
    assert_eq!(
        exit.output.last().map(String::as_str),
        Some("Error: failed to wrap command: refusing to start")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_exits_at_start_names_only_its_status_in_the_reason() {
    let home = Home::new();
    let daemon = home.start(REFUSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    let failed = wait_for_state(&client, &started.id, SessionStateView::Failed).await;

    assert_eq!(
        failed.reason.as_deref(),
        Some("its agent exited with status 3; resume reopens it")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_session_whose_agent_exits_at_once_is_answered_failed() {
    let home = Home::new();
    // Long enough for a loaded runner; the answer comes as soon as the agent exits.
    let settings = cockpit_sessions::Settings {
        early_exit_window: Duration::from_secs(10),
        ..settings()
    };
    let daemon = home.start(REFUSING, settings).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let started = new_session(&client, &root, None).await;

    assert_eq!(started.state, SessionStateView::Failed);
    assert_eq!(
        started.exit.map(|exit| exit.status),
        Some(ExitStatusView::Code { code: 3 })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_agent_exits_with_a_failure_stays_listed() {
    let home = Home::new();
    let daemon = home.start(REFUSING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    wait_for_state(&client, &started.id, SessionStateView::Failed).await;

    let listed = sessions(&client, false).await;

    assert_eq!(
        listed
            .iter()
            .find(|listed| listed.id == started.id)
            .map(|listed| listed.state.clone()),
        Some(SessionStateView::Failed)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_exits_between_ticks_ends_its_session_within_seconds() {
    let home = Home::new();
    let mut settings = settings();
    settings
        .base_environment
        .push(("FAKE_AGENT_SLEEP".into(), "1".into()));
    let daemon = home
        .start_wired(|| {
            let mut wiring = home.wiring(BASELINE, settings.clone());
            wiring.session_tick = Duration::from_secs(600);
            wiring
        })
        .await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    assert_eq!(started.state, SessionStateView::Running);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = sessions(&client, true)
            .await
            .into_iter()
            .find(|session| session.id == started.id)
            .map(|session| session.state);
        if state == Some(SessionStateView::Ended) {
            break;
        }
        assert!(Instant::now() < deadline, "the session stayed {state:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_tmux_the_daemon_starts_and_refuses_new_sessions_naming_tmux() {
    let home = Home::new();
    let daemon = home.start_without_tmux().await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let refused = request(
        &client,
        Command::SessionNew {
            dir: root.display().to_string(),
            agent: None,
            prompt: None,
            clone: None,
            model: None,
            effort: None,
            compaction_threshold: None,
        },
    )
    .await;

    let error = refusal(refused);
    assert_eq!(error.code, ErrorCode::Refused);
    assert!(error.message.contains("tmux"), "{}", error.message);
    home.still_logged(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_tmux_waking_is_refused_and_the_session_stays_asleep() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;
    session_reply(
        &client,
        Command::SessionSleep {
            session: started.id.clone(),
        },
    )
    .await;
    drop(client);
    home.stop(daemon);
    let daemon = home.start_without_tmux().await;
    let client = connect(&daemon).await;

    let refused = request(
        &client,
        Command::SessionWake {
            session: started.id.clone(),
        },
    )
    .await;

    assert_eq!(refusal_code(refused), ErrorCode::Refused);
    assert_eq!(
        sessions(&client, false).await[0].state,
        SessionStateView::Asleep
    );
    home.still_logged(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_tmux_a_running_session_is_left_unrestored_until_tmux_is_back() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;
    drop(client);
    home.stop(daemon);

    let daemon = home.start_without_tmux().await;
    let client = connect(&daemon).await;
    tokio::time::sleep(Duration::from_millis(300)).await;

    let left = sessions(&client, false).await;
    assert_eq!(left[0].launch, started.launch);
    assert_eq!(left[0].state, SessionStateView::Running);
    home.still_logged(1).await;
    assert!(is_alive(first[0].pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launched_session_holds_change_state_over_itself() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let started = new_session(&client, &root, None).await;

    assert!(home.may_report(&started.id).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn ending_a_session_revokes_its_change_state_over_itself() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    session_reply(
        &client,
        Command::SessionEnd {
            session: started.id.clone(),
        },
    )
    .await;

    assert!(!home.may_report(&started.id).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_exits_loses_change_state_over_its_session() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    Process::new("kill")
        .arg(home.launches(1).await[0].pid.to_string())
        .status()
        .unwrap();
    wait_for_state(&client, &started.id, SessionStateView::Ended).await;

    assert!(!home.may_report(&started.id).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_fails_to_restore_loses_change_state_over_itself() {
    let home = Home::new();

    let (session, daemon) = home.fail_a_restore().await;

    let client = connect(&daemon).await;
    wait_for_state(&client, &session, SessionStateView::Failed).await;
    assert!(!home.may_report(&session).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launched_sessions_ask_run_reaches_the_owners_queue_without_a_manual_grant() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let launch = home.launches(1).await.remove(0);

    home.ask_as_agent(&launch, "make test", &root).await;

    let queued = match request(&client, Command::ApprovalQueue).await {
        Ok(Reply::ApprovalQueue { runs, .. }) => runs,
        other => panic!("expected the queue, got {other:?}"),
    };
    let asked: Vec<_> = queued
        .iter()
        .map(|run| (run.session.as_str(), run.command.as_str()))
        .collect();
    assert_eq!(asked, [(started.id.as_str(), "make test")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn ending_a_session_revokes_its_run_commands_over_itself() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    assert!(
        home.may(&started.id, cockpit_authorization::Permission::RunCommands)
            .await
    );

    session_reply(
        &client,
        Command::SessionEnd {
            session: started.id.clone(),
        },
    )
    .await;

    assert!(
        !home
            .may(&started.id, cockpit_authorization::Permission::RunCommands)
            .await
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_fails_to_restore_loses_run_commands_over_itself() {
    let home = Home::new();

    let (session, daemon) = home.fail_a_restore().await;

    let client = connect(&daemon).await;
    wait_for_state(&client, &session, SessionStateView::Failed).await;
    assert!(
        !home
            .may(&session, cockpit_authorization::Permission::RunCommands)
            .await
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn end_stops_the_agent_and_releases_the_clone() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = session_reply(
        &client,
        Command::SessionNew {
            dir: root.display().to_string(),
            agent: None,
            prompt: None,
            clone: Some("work".to_owned()),
            model: None,
            effort: None,
            compaction_threshold: None,
        },
    )
    .await;
    let first = home.launches(1).await;

    let ended = session_reply(
        &client,
        Command::SessionEnd {
            session: started.id.clone(),
        },
    )
    .await;

    assert_eq!(ended.state, SessionStateView::Ended);
    assert!(!is_alive(first[0].pid));
    assert!(
        !home
            .path()
            .join("run/cockpit/sessions")
            .join(&started.id)
            .exists()
    );
    let checkouts = match request(&client, Command::CheckoutList { project: None }).await {
        Ok(Reply::Checkouts { checkouts }) => checkouts,
        other => panic!("{other:?}"),
    };
    let clone = checkouts
        .iter()
        .find(|checkout| checkout.id == started.checkout)
        .unwrap();
    assert_eq!(clone.occupant, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn on_daemon_start_a_session_whose_agent_is_gone_is_reopened_without_a_request() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;
    drop(client);
    home.stop(daemon);
    home.lose_every_agent();

    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;

    let restored = sessions(&client, false).await;
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id, started.id);
    assert_eq!(restored[0].state, SessionStateView::Running);
    assert_eq!(
        restored[0].launch.as_ref().unwrap().kind,
        LaunchKindView::Restore
    );
    let launches = home.launches(2).await;
    assert_eq!(
        (launches[1].mode.as_str(), launches[1].conversation.as_str()),
        ("resume", "conversation-1")
    );
    assert!(is_alive(launches[1].pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn on_daemon_start_a_session_whose_agent_still_runs_keeps_it() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;
    drop(client);
    home.stop(daemon);

    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;

    let kept = sessions(&client, false).await;
    assert_eq!(kept[0].launch, started.launch);
    assert_eq!(kept[0].state, SessionStateView::Running);
    home.still_logged(1).await;
    assert!(is_alive(first[0].pid));
}

/// Issue #284: a session launched by a daemon older than #270 holds `change-state` over
/// itself but not `run-commands`; the daemon that restores it still running grants it.
#[tokio::test(flavor = "multi_thread")]
async fn on_daemon_start_a_session_still_running_without_run_commands_is_granted_it() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;
    home.revoke_over_itself(&started.id, cockpit_authorization::Permission::RunCommands)
        .await;
    assert!(
        !home
            .may(&started.id, cockpit_authorization::Permission::RunCommands)
            .await
    );
    drop(client);
    home.stop(daemon);

    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;

    assert_eq!(
        sessions(&client, false).await[0].launch,
        started.launch,
        "the agent was kept, not relaunched"
    );
    assert!(
        home.may(&started.id, cockpit_authorization::Permission::RunCommands)
            .await
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_restore_is_reported_and_not_retried() {
    let home = Home::new();

    let (session, daemon) = home.fail_a_restore().await;

    let client = connect(&daemon).await;
    let failed = sessions(&client, false).await;
    assert_eq!(failed[0].id, session);
    assert_eq!(failed[0].state, SessionStateView::Failed);
    assert!(
        failed[0].reason.as_ref().unwrap().contains("restore"),
        "{failed:?}"
    );
    drop(client);
    home.stop(daemon);

    let daemon = home.start(UNNAMED, settings()).await;
    let client = connect(&daemon).await;
    assert_eq!(
        sessions(&client, false).await[0].state,
        SessionStateView::Failed
    );
    home.still_logged(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_while_the_provider_withholds_resume_leaves_the_session_asleep_with_its_conversation()
 {
    let home = Home::new();

    let (session, daemon) = home.restore_without_resume().await;

    let client = connect(&daemon).await;
    let deferred = sessions(&client, false).await;
    assert_eq!(deferred[0].id, session);
    assert_eq!(deferred[0].state, SessionStateView::Asleep, "{deferred:?}");
    assert_eq!(deferred[0].conversation.as_deref(), Some("conversation-1"));
    assert_eq!(
        deferred[0].reason.as_deref(),
        Some(
            "restore deferred: fake cannot resume a conversation now: flag --resume in \
             `fake --help` is missing in 9.9.9; it wakes once fake resumes again"
        )
    );
    home.still_logged(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deferred_restore_wakes_on_open_with_its_conversation_once_the_provider_resumes() {
    let home = Home::new();
    let (session, daemon) = home.restore_without_resume().await;
    home.stop(daemon);
    let daemon = home.start(BASELINE, settings()).await;
    let id = cockpit_sessions::SessionId::parse(&session).unwrap();

    let woken = home
        .sessions()
        .wake(&id, cockpit_sessions::WakeCause::Open)
        .await
        .unwrap();

    assert_eq!(woken.state, cockpit_sessions::SessionState::Running);
    let launches = home.launches(2).await;
    assert_eq!(
        (launches[1].mode.as_str(), launches[1].conversation.as_str()),
        ("resume", "conversation-1")
    );
    drop(daemon);
}

/// #1491 on the path of a restart a crash interrupted: its stop is finished, then its
/// conversation waits asleep as any other restore's.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_restart_restored_while_the_provider_withholds_resume_is_left_asleep() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;
    drop(client);
    home.leave_stopping(&started.id, "restart").await;
    home.stop(daemon);

    let daemon = home.start(WITHHOLDING_RESUME, settings()).await;

    let client = connect(&daemon).await;
    let deferred = sessions(&client, false).await;
    assert_eq!(deferred[0].state, SessionStateView::Asleep, "{deferred:?}");
    assert_eq!(deferred[0].conversation.as_deref(), Some("conversation-1"));
    assert!(!is_alive(first[0].pid), "the old agent was stopped");
    home.still_logged(1).await;
}

/// #1520: the session keeps its first launch's mode, so a changed setting does not keep its
/// interrupted restart from waiting asleep (#1491).
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_restart_restored_without_resume_after_a_sandbox_change_is_left_asleep() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;
    drop(client);
    home.leave_stopping(&started.id, "restart").await;
    home.stop(daemon);
    let mut sandboxed = settings();
    sandboxed.owner.sandbox = cockpit_config::AgentSandbox::Required;

    let daemon = home.start(WITHHOLDING_RESUME, sandboxed).await;

    let client = connect(&daemon).await;
    let deferred = sessions(&client, false).await;
    assert_eq!(deferred[0].state, SessionStateView::Asleep, "{deferred:?}");
}

/// #1520: a session whose first launch's mode is not recorded would never wake, so its
/// interrupted restart fails instead of waiting asleep (#1491).
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_restart_restored_without_resume_or_a_sandbox_record_is_left_failed() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.launches(1).await;
    drop(client);
    home.leave_stopping(&started.id, "restart").await;
    home.forget_sandbox_launches().await;
    home.stop(daemon);

    let daemon = home.start(WITHHOLDING_RESUME, settings()).await;

    let client = connect(&daemon).await;
    let failed = sessions(&client, false).await;
    assert_eq!(failed[0].state, SessionStateView::Failed, "{failed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_interrupted_by_a_daemon_crash_is_finished_on_start() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;
    drop(client);
    home.leave_stopping(&started.id, "asleep").await;
    home.stop(daemon);

    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;

    let finished = sessions(&client, false).await;
    assert_eq!(finished[0].state, SessionStateView::Asleep);
    assert!(!is_alive(first[0].pid));
}

/// #205: the stop of an interrupted restart is finished, and a relaunch that then fails is
/// a failed reopen, as for any restore: `failed`, not retried on the next start.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_restart_whose_relaunch_fails_on_start_is_left_failed() {
    let home = Home::new();
    let daemon = home.start(NOT_RESUMING, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let first = home.launches(1).await;
    drop(client);
    home.leave_stopping(&started.id, "restart").await;
    home.stop(daemon);

    let daemon = home.start(NOT_RESUMING, settings()).await;
    let client = connect(&daemon).await;
    let failed = sessions(&client, false).await;
    assert_eq!(failed[0].state, SessionStateView::Failed, "{failed:?}");
    assert!(!is_alive(first[0].pid), "the old agent was stopped");
    drop(client);
    home.stop(daemon);

    let daemon = home.start(NOT_RESUMING, settings()).await;
    let client = connect(&daemon).await;
    assert_eq!(
        sessions(&client, false).await[0].state,
        SessionStateView::Failed
    );
    home.still_logged(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_design_link_is_kept_on_the_session_and_anything_but_a_url_is_refused() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    let linked = session_reply(
        &client,
        Command::SessionLink {
            session: started.id.clone(),
            url: "https://claude.ai/design/canvas-1".to_owned(),
        },
    )
    .await;
    let refused = request(
        &client,
        Command::SessionLink {
            session: started.id.clone(),
            url: "file:///etc/passwd".to_owned(),
        },
    )
    .await;

    assert_eq!(
        linked.design_link.as_deref(),
        Some("https://claude.ai/design/canvas-1")
    );
    assert!(linked.revision > started.revision);
    assert_eq!(refusal_code(refused), ErrorCode::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_gives_a_session_a_budget_and_lifts_it() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let budget = |budget| Command::SessionBudget {
        session: started.id.clone(),
        budget,
    };

    let budgeted = session_reply(&client, budget(TaskBudgetView::Minutes(90))).await;
    let listed = sessions(&client, false).await;
    let lifted = session_reply(&client, budget(TaskBudgetView::NoLimit)).await;

    assert_eq!(budgeted.budget_minutes, Some(90));
    assert!(budgeted.revision > started.revision);
    assert_eq!(listed[0].budget_minutes, Some(90));
    assert_eq!(lifted.budget_minutes, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_budget_of_zero_minutes_is_refused() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    let refused = request(
        &client,
        Command::SessionBudget {
            session: started.id.clone(),
            budget: TaskBudgetView::Minutes(0),
        },
    )
    .await;

    assert_eq!(refusal_code(refused), ErrorCode::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agent_socket_refuses_every_session_command() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let agent = Connection::open(daemon.agent_socket_path(), GENEROUS)
        .await
        .unwrap();
    let session = "s000000000000".to_owned();

    for command in [
        Command::SessionNew {
            dir: "/".to_owned(),
            agent: None,
            prompt: None,
            clone: None,
            model: None,
            effort: None,
            compaction_threshold: None,
        },
        Command::SessionList { ended: false },
        Command::SessionRestart {
            session: session.clone(),
        },
        Command::SessionRestartAll,
        Command::SessionSleep {
            session: session.clone(),
        },
        Command::SessionWake {
            session: session.clone(),
        },
        Command::SessionResume {
            session: session.clone(),
        },
        Command::SessionEnd {
            session: session.clone(),
        },
        Command::SessionLink {
            session: session.clone(),
            url: "https://example.com".to_owned(),
        },
        Command::SessionBudget {
            session: session.clone(),
            budget: TaskBudgetView::Minutes(60),
        },
    ] {
        assert_eq!(
            refusal_code(request(&agent, command).await),
            ErrorCode::NotAuthorized
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_configured_idle_window_decides_when_a_waiting_agent_sleeps() {
    let home = Home::new();
    let config_dir = home.path().join("home/.config/torlek");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        "[sessions]\nidle_sleep_after_minutes = 45\n[agents]\nsandbox = \"off\"\n",
    )
    .unwrap();
    let config = cockpit_config::load(&home.environment(), None, &[]).unwrap();
    let configured = cockpit_sessions::Settings {
        stop: settings().stop,
        ..cockpit_daemon::session_settings(&config)
    };
    let daemon = home.start(BASELINE, configured).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    home.report_as_agent(
        &home.launches(1).await[0],
        cockpit_sessions::AgentState::Waiting,
    )
    .await;

    // 46 minutes at the prompt: past the configured 45, short of the product's 60. The
    // launch moves back too, so the report still belongs to this agent.
    let waiting_since = unix_now() - 46 * 60;
    let database = home.database.lock().unwrap().clone().unwrap();
    let write = database.write().await.unwrap();
    for statement in [
        "UPDATE session_launches SET launched_at = ?1",
        "UPDATE session_reports SET reported_at = ?1",
    ] {
        write.execute(statement, [waiting_since]).await.unwrap();
    }
    write.commit().await.unwrap();

    wait_for_state(&client, &started.id, SessionStateView::Asleep).await;
}

#[test]
fn a_clean_owner_configuration_keeps_the_sessions_product_defaults() {
    let home = Home::new();
    let config = cockpit_config::load(&home.environment(), None, &[]).unwrap();

    let configured = cockpit_daemon::session_settings(&config);
    let product = cockpit_sessions::Settings::default();

    assert_eq!(configured.owner, product.owner);
}

#[path = "sessions/end_sweep.rs"]
mod end_sweep;
#[cfg(target_os = "linux")]
#[path = "sessions/target_prune.rs"]
mod target_prune;

#[path = "sessions/output_catalog.rs"]
mod output_catalog;

#[path = "sessions/no_agent.rs"]
mod no_agent;

/// Settings whose launch deadline passes within a test (#702).
fn short_report_deadline() -> cockpit_sessions::Settings {
    cockpit_sessions::Settings {
        report_deadline: Duration::from_secs(1),
        ..settings()
    }
}

/// Every session's report, as the owner reads them.
async fn agent_reports(client: &Connection) -> Vec<SessionReport> {
    match client.request(Command::AgentReports, GENEROUS).await {
        Ok(Reply::AgentReports { reports }) => reports,
        other => panic!("expected the reports, got {other:?}"),
    }
}

/// The owner's view of `session`'s report, once `is_expected` holds for it.
async fn report_once(
    client: &Connection,
    session: &str,
    is_expected: impl Fn(&SessionReport) -> bool,
) -> SessionReport {
    let deadline = Instant::now() + GENEROUS;
    loop {
        let report = agent_reports(client)
            .await
            .into_iter()
            .find(|report| report.session == session);
        match report {
            Some(report) if is_expected(&report) => return report,
            last if Instant::now() >= deadline => {
                panic!("the report never matched; the last was {last:?}")
            }
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_launch_whose_agent_never_reports_waits_on_the_owner_with_why() {
    let home = Home::new();
    let daemon = home.start(REPORTING, short_report_deadline()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let started = new_session(&client, &root, None).await;

    let report = report_once(&client, &started.id, |report| report.needs_input.is_some()).await;
    assert_eq!(report.question_source, Some(QuestionSource::Dialog));
    assert_eq!(report.state, Some(cockpit_protocol::AgentState::Waiting));
    assert_eq!(
        report.needs_input.as_deref(),
        Some(
            "fake has not reported 1 s after its launch: its terminal may wait on a screen of \
             its own (folder trust, sign-in, update); attach to answer it"
        )
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreported_launch_shows_the_fixture_panes_safe_last_lines() {
    use std::os::unix::fs::PermissionsExt;

    let home = Home::new();
    let fixture = home.path().join("pane-fixture");
    std::fs::write(&fixture, "#!/bin/sh\nprintf '%0400d\n' 0\nprintf '\x1b[31mSign in\x1b[0m now\nNext\x07 step #(unsafe)\n'\n").unwrap();
    std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o755)).unwrap();
    let daemon = home
        .start_wired(|| {
            let mut wiring = home.wiring(REPORTING, short_report_deadline());
            wiring.providers = vec![Arc::new(
                FakeProvider::new(ProviderName::new("fake").unwrap(), home.agent_log())
                    .reporting_at_launch()
                    .running(fixture.clone()),
            )];
            wiring
        })
        .await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;

    let report = report_once(&client, &started.id, |report| report.needs_input.is_some()).await;
    let text = report.needs_input.unwrap();
    assert!(text.contains("Sign in now Next step"), "{text:?}");
    assert!(!text.chars().any(char::is_control), "{text:?}");
    assert!(!text.contains("#("), "{text:?}");
    assert!(text.chars().count() <= 300, "{text:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_agents_first_report_answers_the_unreported_launch() {
    let home = Home::new();
    let daemon = home.start(REPORTING, short_report_deadline()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let launch = home.launches(1).await.remove(0);
    report_once(&client, &started.id, |report| report.needs_input.is_some()).await;

    home.report_as_agent(&launch, cockpit_sessions::AgentState::Working)
        .await;

    let report = report_once(&client, &started.id, |report| {
        report.state == Some(cockpit_protocol::AgentState::Working)
    })
    .await;
    assert_eq!(report.needs_input, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_that_reported_in_time_is_not_flagged() {
    let home = Home::new();
    let daemon = home.start(REPORTING, short_report_deadline()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    let started = new_session(&client, &root, None).await;
    let launch = home.launches(1).await.remove(0);

    home.report_as_agent(&launch, cockpit_sessions::AgentState::Waiting)
        .await;
    // Several passes after the deadline.
    tokio::time::sleep(Duration::from_secs(3)).await;

    let report = report_once(&client, &started.id, |_| true).await;
    assert_eq!(report.needs_input, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_that_reports_only_after_a_first_prompt_is_never_flagged() {
    let home = Home::new();
    let daemon = home
        .start(REPORTING_AFTER_PROMPT, short_report_deadline())
        .await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    new_session(&client, &root, None).await;
    home.launches(1).await;

    // Several passes after the deadline.
    tokio::time::sleep(Duration::from_secs(3)).await;

    assert_eq!(agent_reports(&client).await, Vec::new());
}

/// Starts a session in `dir`, in a new parallel clone when `clone` names its branch.
async fn start_in(client: &Connection, dir: &Path, clone: Option<&str>) -> SessionView {
    session_reply(
        client,
        Command::SessionNew {
            dir: dir.display().to_string(),
            agent: None,
            prompt: None,
            clone: clone.map(str::to_owned),
            model: None,
            effort: None,
            compaction_threshold: None,
        },
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clone_of_a_trusted_project_inherits_its_harness_trust_before_the_agent_runs() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    home.trust_project(&root);

    let session = start_in(&client, &root, Some("feature/x")).await;

    assert_eq!(session.state, SessionStateView::Running);
    assert_eq!(
        FakeProvider::trusted(&home.trust_log()),
        vec![(PathBuf::from(&session.working_dir), root)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clone_of_a_project_not_in_projects_trusted_launches_without_harness_trust() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;

    let session = start_in(&client, &root, Some("feature/x")).await;

    assert_eq!(session.state, SessionStateView::Running);
    assert_eq!(FakeProvider::trusted(&home.trust_log()), Vec::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_in_the_main_checkout_never_records_harness_trust() {
    let home = Home::new();
    let daemon = home.start(BASELINE, settings()).await;
    let client = connect(&daemon).await;
    let root = home.project(&client).await;
    home.trust_project(&root);

    let session = start_in(&client, &root, None).await;

    assert_eq!(session.state, SessionStateView::Running);
    assert_eq!(FakeProvider::trusted(&home.trust_log()), Vec::new());
}

#[path = "sessions/lost_terminal.rs"]
mod lost_terminal;

#[path = "sessions/version_report.rs"]
mod version_report;

#[path = "sessions/claude_trust.rs"]
mod claude_trust;
