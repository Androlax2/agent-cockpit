//! Conformance against an installed OpenCode. Ignored by default because CI has no
//! OpenCode; run it with the OpenCode to check (the nightly job runs the latest, #732):
//!
//! ```text
//! COCKPIT_OPENCODE_PROGRAM=~/.opencode/bin/opencode \
//!   cargo nextest run -p cockpit-opencode --test conformance --run-ignored only
//! ```

mod common;

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use cockpit_opencode::{Bridge, Generation, OpenCode, Server};
use cockpit_provider_api::{Conversation, LaunchRequest, Provider};

#[test]
#[ignore = "needs an installed OpenCode (COCKPIT_OPENCODE_PROGRAM)"]
fn the_installed_opencode_prints_a_version_the_adapter_reads() {
    let opencode = OpenCode::discover(&common::installed(), None).unwrap();

    assert!(opencode.version().is_some());
}

#[test]
#[ignore = "needs an installed OpenCode (COCKPIT_OPENCODE_PROGRAM)"]
fn the_installed_opencode_documents_every_flag_the_adapter_passes() {
    let documented = |arguments: &[&str], flags: &[&str]| {
        let output = Command::new(common::installed())
            .args(arguments)
            .output()
            .unwrap();
        let help = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for flag in flags {
            assert!(help.contains(flag), "{flag} is not in {arguments:?}");
        }
    };

    match installed_generation() {
        Generation::One => documented(&["--help"], &cockpit_opencode::LAUNCH_FLAGS),
        Generation::Two => {
            documented(&["--help"], &cockpit_opencode::TUI_FLAGS_TWO);
            documented(&["serve", "--help"], &cockpit_opencode::SERVE_FLAGS_TWO);
        }
    }
}

fn installed_generation() -> Generation {
    Generation::of(
        OpenCode::discover(&common::installed(), None)
            .unwrap()
            .version(),
    )
}

/// A variable the binary no longer reads would silently drop the password or the plugin.
#[test]
#[ignore = "needs an installed OpenCode (COCKPIT_OPENCODE_PROGRAM)"]
fn the_installed_opencode_reads_every_variable_the_adapter_sets() {
    let binary = std::fs::read(common::installed()).unwrap();

    let variables: &[&str] = match installed_generation() {
        Generation::One => &cockpit_opencode::OPENCODE_VARIABLES,
        Generation::Two => &cockpit_opencode::OPENCODE_VARIABLES_TWO,
    };
    for name in variables {
        assert!(
            binary
                .windows(name.len())
                .any(|window| window == name.as_bytes()),
            "{name} is not in the binary"
        );
    }
}

/// #783: the probe tells a version with the compaction setting by its dotted name in the
/// program; a build that lost it would make the threshold a silent no-op.
#[test]
#[ignore = "needs an installed OpenCode (COCKPIT_OPENCODE_PROGRAM)"]
fn the_installed_opencode_has_the_compaction_setting() {
    let setting = match installed_generation() {
        Generation::One => cockpit_opencode::COMPACTION_RESERVED_SETTING,
        Generation::Two => cockpit_opencode::COMPACTION_BUFFER_SETTING,
    };
    let missing =
        cockpit_provider_api::names_missing_from_file(&common::installed(), &[setting]).unwrap();

    assert!(missing.is_empty(), "{missing:?} not in the binary");
}

/// The server a launch's words start answers its own password only, with its version, and
/// lists native commands. `serve` runs the same server as the TUI without a terminal.
#[test]
#[ignore = "needs an installed OpenCode (COCKPIT_OPENCODE_PROGRAM)"]
fn a_launched_server_answers_its_password_and_lists_commands() {
    let project = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let discovered = OpenCode::discover(&common::installed(), None).unwrap();
    let version = discovered.version().unwrap().to_owned();
    let generation = Generation::of(Some(&version));
    // Only an OpenCode 2 launch needs the bridge, for the server's address and password.
    let bridge = (generation == Generation::Two).then(|| Bridge {
        plugin_dir: project.path().to_owned(),
        bridge_program: env!("CARGO_BIN_EXE_torlek-opencode-bridge").into(),
        cockpit_program: "/unused/torlek".into(),
    });
    let opencode = OpenCode::new(common::installed(), Some(version), bridge);
    let launch = opencode
        .launch(&LaunchRequest {
            working_dir: project.path(),
            session_dir: project.path(),
            conversation: &Conversation::New,
            first_message: None,
            effort: None,
            model: None,
            remote_control: false,
            compaction_threshold: None,
            inherited_trust: None,
        })
        .unwrap();
    let server = Server::from_launch(&launch).unwrap();
    let mut arguments = vec!["serve".to_owned()];
    if generation == Generation::Two {
        arguments.push("--stdio".to_owned());
    }
    arguments.extend(["--hostname".to_owned(), "127.0.0.1".to_owned()]);
    arguments.extend(["--port".to_owned(), server.port().to_string()]);
    let _running = Running(
        Command::new(common::installed())
            .args(arguments)
            .envs(launch.environment.iter().map(|(name, value)| (name, value)))
            .env("HOME", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_STATE_HOME", home.path().join("state"))
            .env("XDG_CACHE_HOME", home.path().join("cache"))
            .current_dir(project.path())
            // `--stdio` ends the server when this closes.
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );

    let version = wait_for_health(&server, Duration::from_secs(30));
    let wrong = Server::new(generation, server.port(), common::new_password())
        .health()
        .unwrap_err();
    // OpenCode 2 lists none until it has loaded the project.
    let ends_at = Instant::now() + Duration::from_secs(10);
    let mut commands = server.commands().unwrap();
    while commands.is_empty() && Instant::now() < ends_at {
        std::thread::sleep(Duration::from_millis(100));
        commands = server.commands().unwrap();
    }

    assert_eq!(Some(version.as_str()), discovered.version());
    assert!(wrong.reason.contains("refused"), "{wrong}");
    assert!(!commands.is_empty());
}

fn wait_for_health(server: &Server, deadline: Duration) -> String {
    let ends_at = Instant::now() + deadline;
    loop {
        match server.health() {
            Ok(version) => return version,
            Err(error) if Instant::now() > ends_at => panic!("the server never answered: {error}"),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Kills the server when the test ends, passed or not.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What the daemon checks at its start on a version not on the tested list (#732); the
/// nightly job runs it on the latest release.
#[test]
#[ignore = "needs an installed OpenCode (COCKPIT_OPENCODE_PROGRAM)"]
fn the_installed_opencode_passes_the_runtime_probe() {
    let opencode = OpenCode::discover(&common::installed(), None).unwrap();

    let found = cockpit_opencode::probe(&common::installed(), opencode.version().unwrap()).unwrap();

    assert!(found.is_clean(), "{}", found.summary());
}
