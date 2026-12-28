//! A clean home with the real `cockpit-daemon` running in it and a fake `git` first on its
//! `PATH`. The fake logs every call, then runs the machine's Git, with GitHub URLs redirected
//! to a local bare repository so pushes and pull-request fetches stay on this machine.
#![allow(
    dead_code,
    reason = "each test file uses a different part of the fixture"
)]

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Long enough never to fire in a passing test, short enough to fail a hung one quickly.
const GENEROUS: Duration = Duration::from_secs(60);
/// The origin every fixture project pushes to; the fake redirects it to [`TestHome::github`].
pub const GITHUB_URL: &str = "https://github.com/example/app.git";

/// The fake `git`. It appends its arguments to `$FAKE_GIT_LOG`, exits 128 when one argument
/// equals `$FAKE_GIT_FAIL`, and runs `$FAKE_GIT_REAL`. For `push`, `fetch` and `ls-remote` only, it inserts
/// two settings after the caller's leading `-c` pairs, where they win over the caller's own,
/// so the transfer goes to the local bare repository while every check reads the configured
/// GitHub URL.
const FAKE_GIT: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_GIT_LOG"
for argument in "$@"; do
    if [ -n "$FAKE_GIT_FAIL" ] && [ "$argument" = "$FAKE_GIT_FAIL" ]; then
        echo "fake git: $FAKE_GIT_FAIL fails" >&2
        exit 128
    fi
done
remaining=$#
inserted=no
while [ "$remaining" -gt 0 ]; do
    argument=$1
    shift
    remaining=$((remaining - 1))
    if [ "$inserted" = no ] && [ "$argument" = -c ] && [ "$remaining" -gt 0 ]; then
        set -- "$@" -c "$1"
        shift
        remaining=$((remaining - 1))
        continue
    fi
    if [ "$inserted" = no ]; then
        case "$argument" in
            push | fetch | ls-remote)
                set -- "$@" -c "url.file://$FAKE_GIT_GITHUB_DIR.insteadOf=$FAKE_GIT_GITHUB_URL" \
                    -c protocol.file.allow=always
                ;;
        esac
        inserted=yes
    fi
    set -- "$@" "$argument"
done
exec "$FAKE_GIT_REAL" "$@"
"#;

pub struct TestHome {
    pub root: tempfile::TempDir,
    /// Arguments that make the fake `git` fail, set before starting the daemon.
    pub failing_git_argument: Option<String>,
    /// Extra variables for the daemon only.
    pub daemon_env: Vec<(String, String)>,
}

impl TestHome {
    pub fn new() -> TestHome {
        let root = tempfile::tempdir().expect("a temporary home");
        let home = TestHome {
            root,
            failing_git_argument: None,
            daemon_env: Vec::new(),
        };
        // `tmux`: the daemon's `TMUX_TMPDIR`, never tmux's default socket directory, where
        // the owner's installed Torlek runs (#845).
        for private in ["run", "tmux"] {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(home.home().join(private))
                .unwrap();
        }
        std::fs::create_dir_all(home.home().join("bin")).unwrap();
        let fake = home.home().join("bin/git");
        std::fs::write(&fake, FAKE_GIT).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Provider discovery must not run the host's launchers, which may invoke Git too.
        for provider in ["claude", "codex", "opencode", "qwen"] {
            let program = home.home().join("bin").join(provider);
            std::fs::write(&program, "#!/bin/sh\nexit 127\n").unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        real_git(
            &home.home(),
            &["init", "--quiet", "--bare", home.github().to_str().unwrap()],
        );
        home
    }

    /// The canonical home: macOS's temporary directory is behind a symbolic link.
    pub fn home(&self) -> PathBuf {
        self.root.path().canonicalize().unwrap()
    }

    /// The bare repository standing in for GitHub.
    pub fn github(&self) -> PathBuf {
        self.home().join("github.git")
    }

    pub fn git_log(&self) -> Vec<String> {
        std::fs::read_to_string(self.home().join("git.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// `<home>/projects/<name>`: a repository with one commit on `main`, pushed to the fake
    /// GitHub, whose origin is [`GITHUB_URL`].
    pub fn project(&self, name: &str) -> PathBuf {
        let root = self.home().join("projects").join(name);
        std::fs::create_dir_all(&root).unwrap();
        real_git(&root, &["init", "--quiet", "--initial-branch=main"]);
        std::fs::write(root.join("README"), "fixture\n").unwrap();
        commit_all(&root, "initial");
        real_git(
            &root,
            &["push", "--quiet", self.github().to_str().unwrap(), "main"],
        );
        real_git(&root, &["remote", "add", "origin", GITHUB_URL]);
        real_git(
            &root,
            &[
                "fetch",
                "--quiet",
                self.github().to_str().unwrap(),
                "+main:refs/remotes/origin/main",
            ],
        );
        root
    }

    pub fn trust(&self, root: &Path) {
        self.set_owner_table(
            "projects",
            &format!("trusted = [{:?}]", root.display().to_string()),
        );
    }

    /// `agents.sandbox = "required"`, the product default, written in the owner's
    /// configuration, under which a network grant matters (#1256).
    #[allow(dead_code, reason = "not every test binary sandboxes")]
    pub fn require_sandbox(&self) {
        self.set_owner_table("agents", "sandbox = \"required\"");
    }

    /// `agents.sandbox = "off"`, the owner's rollback (#833): the daemon runs agents and
    /// checks unsandboxed, as a host without `torlek-sandbox` beside the test daemon must.
    #[allow(dead_code, reason = "not every test binary runs unsandboxed")]
    pub fn allow_unsandboxed(&self) {
        self.set_owner_table("agents", "sandbox = \"off\"");
    }

    /// Replaces the owner configuration's `[table]` with `body`, keeping its other tables.
    fn set_owner_table(&self, table: &str, body: &str) {
        let config = self.home().join("config/torlek-dev");
        std::fs::create_dir_all(&config).unwrap();
        let file = config.join("config.toml");
        let existing = std::fs::read_to_string(&file).unwrap_or_default();
        let header = format!("[{table}]");
        let mut kept = String::new();
        let mut is_replaced_table = false;
        for line in existing.lines() {
            if line.starts_with('[') {
                is_replaced_table = line == header;
            }
            if !is_replaced_table {
                kept.push_str(line);
                kept.push('\n');
            }
        }
        kept.push_str(&format!("{header}\n{body}\n"));
        std::fs::write(file, kept).unwrap();
    }

    #[allow(
        dead_code,
        reason = "not every test binary configures a project's mode"
    )]
    pub fn set_project_sandbox(&self, project: &str, mode: &str) {
        self.set_owner_table("agents.project_sandbox", &format!("{project} = \"{mode}\""));
    }

    pub fn base_command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("HOME", self.home())
            .env("XDG_STATE_HOME", self.home().join("state"))
            .env("XDG_CONFIG_HOME", self.home().join("config"))
            .env("XDG_RUNTIME_DIR", self.home().join("run"))
            .env("TMUX_TMPDIR", self.home().join("tmux"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Starts the daemon with the fake `git` first on its `PATH` and waits for `ready`.
    pub fn start(&self) -> RunningDaemon {
        let mut command = self.base_command(&daemon_binary());
        let path = format!(
            "{}:{}",
            self.home().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        command
            .env("PATH", path)
            .env("FAKE_GIT_LOG", self.home().join("git.log"))
            .env("FAKE_GIT_REAL", real_git_program())
            .env("FAKE_GIT_GITHUB_DIR", self.github())
            .env("FAKE_GIT_GITHUB_URL", GITHUB_URL);
        if let Some(argument) = &self.failing_git_argument {
            command.env("FAKE_GIT_FAIL", argument);
        }
        for (variable, value) in &self.daemon_env {
            command.env(variable, value);
        }
        let mut child = command.spawn().expect("the daemon binary runs");
        let stdout = child.stdout.take().expect("stdout is piped");
        let (lines, ready) = mpsc::channel();
        std::thread::spawn(move || {
            let mut first = String::new();
            let _ = BufReader::new(stdout).read_line(&mut first);
            let _ = lines.send(first);
        });
        let line = ready.recv_timeout(GENEROUS).unwrap_or_default();
        let mut daemon = RunningDaemon { child };
        if !line.starts_with("ready ") {
            let mut stderr = String::new();
            let _ = daemon.child.kill();
            let _ = daemon
                .child
                .stderr
                .take()
                .map(|mut pipe| pipe.read_to_string(&mut stderr));
            panic!("the daemon did not report ready: stdout {line:?}, stderr {stderr:?}");
        }
        daemon
    }

    /// Runs `cockpit <arguments>` and waits for it.
    pub fn cockpit(&self, arguments: &[&str]) -> Output {
        self.base_command(Path::new(env!("CARGO_BIN_EXE_torlek")))
            .args(arguments)
            .output()
            .expect("the cockpit binary runs")
    }

    /// Runs `cockpit <arguments>` from `dir` and waits for it.
    pub fn cockpit_in(&self, dir: &Path, arguments: &[&str]) -> Output {
        self.base_command(Path::new(env!("CARGO_BIN_EXE_torlek")))
            .current_dir(dir)
            .args(arguments)
            .output()
            .expect("the cockpit binary runs")
    }

    /// Runs `cockpit <arguments>`, failing the test unless it succeeds; returns stdout.
    pub fn cockpit_ok(&self, arguments: &[&str]) -> String {
        let output = self.cockpit(arguments);
        assert!(
            output.status.success(),
            "cockpit {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// Runs `cockpit <arguments>`, failing the test if it succeeds; returns stderr.
    pub fn cockpit_err(&self, arguments: &[&str]) -> String {
        let output = self.cockpit(arguments);
        assert!(
            !output.status.success(),
            "cockpit {arguments:?} succeeded: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        String::from_utf8(output.stderr).unwrap()
    }
}

pub struct RunningDaemon {
    child: Child,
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

/// The `cockpit-daemon` binary of the same profile as the `cockpit` under test. The CLI may
/// not depend on the daemon crate (rule `nothing -> daemon`), so Cargo has not built it for
/// this test: build it here.
///
/// The build selects the workspace and an example, which turns on the dev-dependencies: Cargo
/// then resolves the features `cargo nextest run --workspace` built with and reuses that run's
/// daemon as it is. `-p cockpit-daemon` resolves other features, and compiled the daemon and its
/// workspace crates once more in every gate (#997). Only the daemon's own targets are named, so
/// the `torlek` under test is never relinked.
///
/// Nextest runs every test in its own process, so each would start its own Cargo and queue on
/// its build lock. Under nextest the processes of one run share a lock and a marker file in
/// the profile directory: the first builds and records `NEXTEST_RUN_ID` (and the error, when
/// the build failed, so the rest fail at once instead of each repeating the build), the rest
/// reuse that result. Without nextest there is no run to share, so every call builds.
fn daemon_binary() -> PathBuf {
    let cli = Path::new(env!("CARGO_BIN_EXE_torlek"));
    let profile_dir = cli.parent().expect("the binary is in a profile directory");
    let profile = match profile_dir.file_name().and_then(|name| name.to_str()) {
        Some("debug") => "dev",
        Some(name) => name,
        None => panic!("unexpected binary path {}", cli.display()),
    };
    match std::env::var("NEXTEST_RUN_ID") {
        Ok(run_id) => build_daemon_once_per_run(profile_dir, profile, &run_id),
        Err(_) => build_daemon(profile).unwrap_or_else(|failure| panic!("{failure}")),
    }
    profile_dir.join("torlek-daemon")
}

fn build_daemon_once_per_run(profile_dir: &Path, profile: &str, run_id: &str) {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(profile_dir.join("torlek-daemon-build.lock"))
        .expect("the daemon build lock opens");
    lock.lock().expect("the daemon build lock is taken");
    let marker = profile_dir.join("torlek-daemon-build.run");
    let recorded = std::fs::read_to_string(&marker).unwrap_or_default();
    // First line: the run id. The rest: the build's failure, empty when it succeeded.
    let (recorded_run_id, recorded_failure) = recorded.split_once('\n').unwrap_or((&recorded, ""));
    if recorded_run_id == run_id {
        assert!(recorded_failure.is_empty(), "{recorded_failure}");
        if profile_dir.join("torlek-daemon").is_file() {
            return;
        }
    }
    let failure = build_daemon(profile).err().unwrap_or_default();
    std::fs::write(&marker, format!("{run_id}\n{failure}"))
        .expect("the daemon build marker is written");
    assert!(failure.is_empty(), "{failure}");
}

fn build_daemon(profile: &str) -> Result<(), String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let arguments = [
        "build",
        "--locked",
        "--quiet",
        "--profile",
        profile,
        "--workspace",
        "--bin",
        "torlek-daemon",
        "--example",
        "cockpit-e2e-daemon",
        "--manifest-path",
    ];
    let built = Command::new(env!("CARGO"))
        .args(arguments)
        .arg(&manifest)
        .output()
        .expect("cargo runs");
    if built.status.success() {
        return Ok(());
    }
    Err(format!(
        "building torlek-daemon failed; run `cargo {} {}` to see why: {}",
        arguments.join(" "),
        manifest.display(),
        String::from_utf8_lossy(&built.stderr)
    ))
}

/// The machine's Git, found on the test's own `PATH`.
fn real_git_program() -> PathBuf {
    let path = std::env::var_os("PATH").expect("PATH is set");
    std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git is installed")
}

/// Runs the machine's Git with a fixed identity, failing the test when it fails.
pub fn real_git(dir: &Path, arguments: &[&str]) -> String {
    let output = Command::new(real_git_program())
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
        ])
        .args(["-c", "protocol.file.allow=always"])
        .args(arguments)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

pub fn commit_all(dir: &Path, message: &str) {
    real_git(dir, &["add", "--all"]);
    real_git(dir, &["commit", "--quiet", "-m", message]);
}
