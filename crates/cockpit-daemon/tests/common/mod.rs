//! A clean home in a temporary directory and the `cockpit-daemon` binary started in it.
#![allow(
    dead_code,
    reason = "each test file uses a different part of the fixture"
)]

use crate::candidate;

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use cockpit_agent_channel::{LaunchToken, ProcessIdentity};
use cockpit_authorization::{Permission, Scope, SessionId};
use cockpit_client::{ClientError, Connection};
use cockpit_protocol::{ProtocolError, Reply};

/// Whether `pid` runs: a zombie, killed but not yet reaped, does not.
pub fn is_alive(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| !stat.contains(") Z "))
}

/// The profile directory of a daemon this test build runs without `--profile`: a build
/// outside a release bundle runs profile `dev` (#196).
pub const BUILD_PROFILE_DIR: &str = "torlek-dev";

/// Long enough never to fire in a passing test, short enough to fail a hung one quickly.
pub const GENEROUS: Duration = Duration::from_secs(10);

pub struct TestHome {
    pub root: tempfile::TempDir,
    /// `XDG_RUNTIME_DIR`, or `None` to leave it unset as on macOS.
    pub runtime_base: Option<PathBuf>,
    /// `false` leaves `XDG_STATE_HOME` and `XDG_CONFIG_HOME` unset, so the daemon derives
    /// them from `HOME`; [`TestHome::bare`] also leaves `XDG_RUNTIME_DIR` unset.
    pub sets_xdg_dirs: bool,
    pub log_level: Option<String>,
    /// The daemon's `PATH`; unset by default, so it finds no agent program.
    pub path: Option<std::ffi::OsString>,
    /// The daemon's `SHELL`, the approval shell; unset by default, so it is `/bin/sh`.
    pub shell: Option<PathBuf>,
    /// The daemon's `TMUX_TMPDIR`, `<home>/tmux` (created 0700): never tmux's default
    /// socket directory, where the owner's installed Torlek runs (#845).
    pub tmux_tmpdir: PathBuf,
}

impl TestHome {
    pub fn new() -> TestHome {
        let root = tempfile::tempdir().expect("a temporary home");
        let runtime_base = root.path().join("run");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&runtime_base)
            .expect("the runtime base is creatable");
        let tmux_tmpdir = private_tmux_tmpdir(root.path());
        TestHome {
            root,
            runtime_base: Some(runtime_base),
            sets_xdg_dirs: true,
            log_level: None,
            path: None,
            shell: None,
            tmux_tmpdir,
        }
    }

    /// A home with nothing in it but [`TestHome::tmux_tmpdir`], and only `HOME` and
    /// `TMUX_TMPDIR` in the environment. Under `/tmp`: without
    /// `XDG_RUNTIME_DIR` the agent socket is `<home>/.local/state/torlek-dev/run/agent/agent.sock`,
    /// which under macOS's `/var/folders/…/T` exceeds the 104-byte socket path limit.
    pub fn bare() -> TestHome {
        let root = tempfile::tempdir_in("/tmp").expect("a temporary home");
        let tmux_tmpdir = private_tmux_tmpdir(root.path());
        TestHome {
            root,
            runtime_base: None,
            sets_xdg_dirs: false,
            log_level: None,
            path: None,
            shell: None,
            tmux_tmpdir,
        }
    }

    pub fn home(&self) -> &Path {
        self.root.path()
    }

    pub fn state_home(&self) -> PathBuf {
        if self.sets_xdg_dirs {
            self.home().join("state")
        } else {
            self.home().join(".local/state")
        }
    }

    pub fn socket_dir(&self) -> PathBuf {
        match &self.runtime_base {
            Some(base) => base.join(BUILD_PROFILE_DIR),
            None => self.state_home().join(BUILD_PROFILE_DIR).join("run"),
        }
    }

    pub fn socket_path(&self) -> PathBuf {
        self.socket_dir().join(cockpit_config::DAEMON_SOCKET)
    }

    pub fn agent_socket_path(&self) -> PathBuf {
        self.socket_dir()
            .join(cockpit_config::AGENT_SOCKET_DIR)
            .join(cockpit_config::AGENT_SOCKET)
    }

    /// The state database the daemon opens, for a test to prepare while no daemon runs.
    pub async fn open_state(&self) -> cockpit_turso::Database {
        let state_dir = self.state_home().join(BUILD_PROFILE_DIR);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&state_dir)
            .expect("the state directory is creatable");
        cockpit_turso::Database::open(&state_dir.join("state.db"), &cockpit_daemon::MIGRATION_SETS)
            .await
            .expect("the state database opens")
    }

    /// The owner's `config.toml` the daemon reads.
    pub fn config_file(&self) -> PathBuf {
        let config_home = if self.sets_xdg_dirs {
            self.home().join("config")
        } else {
            self.home().join(".config")
        };
        config_home.join(BUILD_PROFILE_DIR).join("config.toml")
    }

    pub fn log_file(&self) -> PathBuf {
        self.state_home()
            .join(BUILD_PROFILE_DIR)
            .join("logs/daemon/cockpit.log")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(candidate::program("torlek-daemon"));
        command
            .env_clear()
            .env("HOME", self.home())
            .env("TMUX_TMPDIR", &self.tmux_tmpdir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.sets_xdg_dirs {
            command
                .env("XDG_STATE_HOME", self.state_home())
                .env("XDG_CONFIG_HOME", self.home().join("config"));
        }
        if let Some(base) = &self.runtime_base {
            command.env("XDG_RUNTIME_DIR", base);
        }
        if let Some(level) = &self.log_level {
            command.env("TORLEK_LOG_LEVEL", level);
        }
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        if let Some(shell) = &self.shell {
            command.env("SHELL", shell);
        }
        candidate::configure(&mut command);
        command
    }

    /// Starts the daemon and waits for its `ready` line.
    pub fn start(&self) -> RunningDaemon {
        candidate::unconfine_runs(&self.config_file());
        candidate::unsandbox_agents(&self.config_file());
        let mut child = self.command().spawn().expect("the daemon binary runs");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (lines, ready) = mpsc::channel();
        std::thread::spawn(move || {
            let mut first = String::new();
            let _ = BufReader::new(stdout).read_line(&mut first);
            let _ = lines.send(first);
        });
        let line = ready.recv_timeout(GENEROUS).unwrap_or_default();
        let mut daemon = RunningDaemon { child };
        if line.trim() != format!("ready {}", self.socket_path().display()) {
            let mut stderr = String::new();
            let _ = daemon.child.kill();
            let _ = daemon
                .child
                .stderr
                .take()
                .map(|mut pipe| pipe.read_to_string(&mut stderr));
            panic!("the daemon did not report ready: stdout {line:?}, stderr {stderr:?}");
        }
        candidate::assert_running_candidate(daemon.child.id());
        daemon
    }

    /// Runs the daemon expecting it to exit on its own.
    pub fn run_to_exit(&self) -> Output {
        self.run_with(&[])
    }

    /// Runs the daemon's program with `arguments`, expecting it to exit on its own.
    pub fn run_with(&self, arguments: &[&str]) -> Output {
        let child = self
            .command()
            .args(arguments)
            .spawn()
            .expect("the daemon binary runs");
        let (done, exited) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(child.wait_with_output());
        });
        exited
            .recv_timeout(GENEROUS)
            .expect("the daemon exits")
            .expect("its output is readable")
    }

    /// The daemon's log once it holds `needle`, or as it is after [`GENEROUS`]. Records
    /// reach the file through the log writer thread, in the order they were made.
    pub fn log_once_it_contains(&self, needle: &str) -> String {
        let deadline = std::time::Instant::now() + GENEROUS;
        loop {
            let log = std::fs::read_to_string(self.log_file()).unwrap_or_default();
            if log.contains(needle) || std::time::Instant::now() > deadline {
                return log;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Launches `session` rooted at `root` while no daemon runs, granted `permission` over
    /// itself when one is given.
    pub async fn launch(
        &self,
        session: &str,
        root: &ProcessIdentity,
        permission: Option<Permission>,
    ) -> LaunchToken {
        let session = SessionId::new(session).expect("a valid session id");
        let database = self.open_state().await;
        let write = database.write().await.unwrap();
        let token = cockpit_agent_channel::mint(&write, &session).await.unwrap();
        cockpit_agent_channel::record_root(&write, &session, root)
            .await
            .unwrap();
        if let Some(permission) = permission {
            cockpit_authorization::grant(
                &write,
                &session,
                permission,
                &Scope::Session(session.clone()),
            )
            .await
            .unwrap();
        }
        write.commit().await.unwrap();
        token
    }

    pub async fn connect(&self) -> Connection {
        Connection::open(&self.socket_path(), GENEROUS)
            .await
            .expect("the daemon accepts the handshake")
    }

    pub async fn connect_agent(&self) -> Connection {
        Connection::open(&self.agent_socket_path(), GENEROUS)
            .await
            .expect("the daemon accepts the handshake on the agent socket")
    }
}

pub struct RunningDaemon {
    pub child: Child,
}

impl RunningDaemon {
    /// `kill -9`: no cleanup runs, as after a crash.
    pub fn kill(mut self) {
        self.child.kill().expect("the daemon is killable");
        self.child.wait().expect("the daemon is reaped");
    }
}

impl Drop for RunningDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// How long a check that something did not happen keeps looking: a fake agent the daemon
/// launched by mistake has logged well within it.
pub const SETTLE: Duration = Duration::from_millis(500);

fn private_tmux_tmpdir(home: &Path) -> PathBuf {
    let tmux_tmpdir = home.join("tmux");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&tmux_tmpdir)
        .expect("the home's tmux directory is creatable");
    tmux_tmpdir
}

/// Seconds since 1970, the clock the daemon stamps rows with.
pub fn unix_now() -> i64 {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(elapsed.as_secs()).unwrap()
}

/// What `read` returns once it holds `count` entries, for a log a fake agent writes from its
/// own shell after tmux starts it: the daemon's reply about a launch can arrive before the
/// agent's line, and an agent stopped before it writes never does, so a test waits for a
/// launch before it reads it or stops that agent (#231, #235, #257). Panics on more than
/// `count`, or when [`GENEROUS`] runs out first. The fake provider's launch cannot instead
/// return after the agent logged: a provider only builds the command and the daemon spawns
/// it, so that would need a product hook for a test.
pub async fn once_logged<T: std::fmt::Debug>(count: usize, read: impl Fn() -> Vec<T>) -> Vec<T> {
    let deadline = std::time::Instant::now() + GENEROUS;
    loop {
        let logged = read();
        assert!(
            logged.len() <= count,
            "expected {count} entries, the agent logged {logged:?}"
        );
        if logged.len() == count {
            return logged;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the agent logged {} of {count} entries: {logged:?}",
            logged.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What `read` returns once it holds `count` entries and still holds them [`SETTLE`] later:
/// for checks that no further launch happened, which a single read right after a reply
/// could not see (it would pass vacuously). The niceness and idle-scheduling tests likewise
/// wait until the leader exec'd the program: before that it is the `nice`/`chrt` shim and
/// `inspect` truly reports the inherited value.
pub async fn still_logged<T: std::fmt::Debug>(count: usize, read: impl Fn() -> Vec<T>) -> Vec<T> {
    let mut logged = once_logged(count, &read).await;
    let settled = std::time::Instant::now() + SETTLE;
    while std::time::Instant::now() < settled {
        tokio::time::sleep(Duration::from_millis(20)).await;
        logged = read();
        assert_eq!(
            logged.len(),
            count,
            "a further entry was logged: {logged:?}"
        );
    }
    logged
}

/// The sessions' product settings with the owner's one named opt-out, `agents.sandbox =
/// "off"` (#61): in-process daemons launch the `fake` provider's shell agent, for which no
/// sandbox has a profile.
pub fn unsandboxed_settings() -> cockpit_sessions::Settings {
    let product = cockpit_sessions::Settings::default();
    cockpit_sessions::Settings {
        owner: cockpit_config::SessionSettings {
            sandbox: cockpit_config::AgentSandbox::Off,
            ..product.owner
        },
        ..product
    }
}

/// The product's run settings with the owner's one named opt-out, `agents.confined_runs =
/// "off"` (#1387): an in-process daemon's supervisor is the test's, and the tests of
/// confined runs give theirs a fake systemd.
pub fn unconfined_run_settings() -> cockpit_approvals::RunSettings {
    cockpit_approvals::RunSettings {
        confinement: cockpit_approvals::RunConfinement::Off,
        ..cockpit_daemon::run_settings(Vec::new()).unwrap()
    }
}

/// What an in-process daemon is wired with in tests: a private tmux server in `dir`, never
/// the user's, `providers`, and a home of its own in `dir/home`.
pub fn wiring_in(
    dir: &Path,
    providers: Vec<std::sync::Arc<dyn cockpit_provider_api::Provider>>,
) -> cockpit_daemon::Wiring {
    cockpit_daemon::Wiring {
        tmux: cockpit_tmux::ServerSpec {
            tmux: PathBuf::from("tmux"),
            socket: dir.join("tmux.sock"),
            config_path: dir.join("tmux.conf"),
            history_limit: 10_000,
        },
        git: cockpit_projects::Git::from_path(),
        // No in-process test pushes as an agent: `agent_push` runs the daemon binary.
        secret_scanner: cockpit_projects::SecretScanner::with_program(PathBuf::from(
            "/nonexistent/gitleaks",
        )),
        providers,
        unavailable_providers: Vec::new(),
        sessions: unsandboxed_settings(),
        desktop_environment: Vec::new(),
        // No test reads the desktop's clipboard: one that pastes an image names its own fake.
        clipboard_reader: PathBuf::from("/nonexistent/wl-paste"),
        sandbox_launcher: PathBuf::from("/nonexistent/torlek-sandbox"),
        session_tick: Duration::from_secs(3600),
        quota_resume_tick: Duration::from_secs(3600),
        exit_sweep: cockpit_daemon::EXIT_SWEEP,
        run_settings: unconfined_run_settings(),
        environment: cockpit_config::Environment {
            home: Some(dir.join("home").into()),
            ..cockpit_config::Environment::default()
        },
        // A test runs its passes with `queue-dispatch`, not on a timer.
        scheduling: cockpit_scheduling::Settings {
            interval: Duration::from_secs(3600),
            ..cockpit_scheduling::Settings::default()
        },
        feed_buffer_bytes: 1024 * 1024,
        quota: None,
        cost: None,
        economy: std::collections::BTreeMap::new(),
        target_prune_minute: cockpit_daemon::MINUTE,
    }
}

/// The daemon's refusal of a request expected to be refused.
pub fn refused(reply: Result<Reply, ClientError>) -> ProtocolError {
    match reply {
        Err(ClientError::Daemon(error)) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}
