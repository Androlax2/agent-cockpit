//! `torlek-opencode-bridge session` as a process (#1492), against a fake `opencode` whose
//! server announces its address and stops when its standard input closes, as `serve --stdio`
//! does.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const PASSWORD: &str = "5f0c2d1e9a8b7c6d5e4f3a2b1c0d9e8f";

/// A fake `opencode`: `serve` runs `server`, with the port in `$6`; the terminal UI records
/// its words and exits 3.
fn fake_opencode(dir: &Path, server: &str) -> std::path::PathBuf {
    common::script(
        dir,
        "opencode",
        &format!(
            "cd '{}'\nif [ \"$1\" = serve ]; then\n  printf '%s\\n' \"$@\" > server.args\n  \
             echo $$ > server.pid\n  {server}\n  echo stopped > server.stopped\n  exit 0\nfi\n\
             printf '%s\\n' \"$@\" > ui.args\nexit 3",
            dir.display()
        ),
    )
}

const ANNOUNCING: &str = "echo \"{\\\"url\\\":\\\"http://127.0.0.1:$6\\\"}\"; cat > /dev/null";

fn session(dir: &Path, opencode: &Path, port: u16, ui: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_torlek-opencode-bridge"));
    command
        .args(["session", "--opencode"])
        .arg(opencode)
        .arg("--log")
        .arg(dir.join("opencode-server.log"))
        .args(["--port", &port.to_string(), "--hostname", "127.0.0.1"])
        .args(ui)
        .env("OPENCODE_PASSWORD", PASSWORD)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn lines(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    text.lines().map(str::to_owned).collect()
}

fn errors(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Answers each request on a port of its own with the next of `answers`: status and body.
fn api(answers: &'static [(u16, &'static str)]) -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for (status, body) in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let request = BufReader::new(stream.try_clone().unwrap()).lines();
            request
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .for_each(drop);
            write!(
                stream,
                "HTTP/1.1 {status} x\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    port
}

#[test]
fn the_terminal_ui_joins_the_private_server_which_stops_after_it() {
    let dir = tempfile::tempdir().unwrap();
    let opencode = fake_opencode(dir.path(), ANNOUNCING);

    let output = session(dir.path(), &opencode, 41731, &["--prompt=--fix it"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(
        lines(&dir.path().join("server.args")),
        [
            "serve",
            "--stdio",
            "--hostname",
            "127.0.0.1",
            "--port",
            "41731"
        ]
    );
    assert_eq!(
        lines(&dir.path().join("ui.args")),
        ["--server", "http://127.0.0.1:41731", "--prompt=--fix it"]
    );
    assert!(dir.path().join("server.stopped").exists());
}

/// Another program may have taken the port: its address is never handed to the terminal UI.
#[test]
fn a_server_that_does_not_listen_where_it_should_fails_naming_its_log() {
    for (server, why) in [
        ("echo 'port in use' >&2; exit 1", "ended before it listened"),
        (
            "echo '{\"url\":\"http://127.0.0.1:1\"}'; cat > /dev/null",
            "not on",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let opencode = fake_opencode(dir.path(), server);

        let output = session(dir.path(), &opencode, 41731, &[]).output().unwrap();

        assert_eq!(output.status.code(), Some(1));
        let errors = errors(&output);
        assert!(
            errors.contains(why) && errors.contains("opencode-server.log"),
            "{errors}"
        );
        assert!(!dir.path().join("ui.args").exists());
    }
}

#[test]
fn a_killed_session_leaves_no_server() {
    let dir = tempfile::tempdir().unwrap();
    // The terminal UI never ends by itself.
    let opencode = common::script(
        dir.path(),
        "opencode",
        &format!(
            "cd '{}'\nif [ \"$1\" = serve ]; then {ANNOUNCING}; echo stopped > server.stopped; exit; fi\n\
             echo $$ > ui.pid.partial; mv ui.pid.partial ui.pid\nexec sleep 30",
            dir.path().display()
        ),
    );
    let mut launcher = session(dir.path(), &opencode, 41731, &[]).spawn().unwrap();
    wait_for(&dir.path().join("ui.pid"));

    launcher.kill().unwrap();
    launcher.wait().unwrap();

    wait_for(&dir.path().join("server.stopped"));
    let ui = lines(&dir.path().join("ui.pid"));
    Command::new("kill").arg(&ui[0]).status().unwrap();
}

fn wait_for(path: &Path) {
    let until = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(Instant::now() < until, "{} never came", path.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// OpenCode 2 converts OpenCode 1's conversations after it starts to answer.
#[test]
fn a_resumed_conversation_waits_until_it_is_converted() {
    let dir = tempfile::tempdir().unwrap();
    let opencode = fake_opencode(dir.path(), ANNOUNCING);
    let port = api(&[
        (503, ""),
        (404, "{}"),
        (200, r#"{"status":"running","progress":{"label":"x"}}"#),
        (200, "{}"),
    ]);

    let output = session(dir.path(), &opencode, port, &["--session", "ses_1"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3), "{}", errors(&output));
    assert_eq!(
        lines(&dir.path().join("ui.args"))[2..],
        ["--session", "ses_1"]
    );
}

#[test]
fn a_conversation_converted_between_two_requests_is_resumed() {
    let dir = tempfile::tempdir().unwrap();
    let opencode = fake_opencode(dir.path(), ANNOUNCING);
    let port = api(&[(404, "{}"), (200, r#"{"status":"completed"}"#), (200, "{}")]);

    let output = session(dir.path(), &opencode, port, &["--session", "ses_1"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3), "{}", errors(&output));
}

/// The terminal UI would keep trying to reach its server.
#[test]
fn a_server_that_ends_during_the_session_ends_it_naming_its_log() {
    let dir = tempfile::tempdir().unwrap();
    let opencode = common::script(
        dir.path(),
        "opencode",
        &format!(
            "cd '{}'\nif [ \"$1\" = serve ]; then echo \"{{\\\"url\\\":\\\"http://127.0.0.1:$6\\\"}}\"; \
             while [ ! -e ui.started ]; do sleep 0.02; done; exit 7; fi\n\
             trap 'echo ended > ui.ended; exit 0' TERM\n: > ui.started\n\
             while :; do sleep 0.02; done",
            dir.path().display()
        ),
    );

    let output = session(dir.path(), &opencode, 41731, &[]).output().unwrap();

    assert_eq!(output.status.code(), Some(1));
    let errors = errors(&output);
    assert!(errors.contains("ended during the session"), "{errors}");
    assert!(errors.contains("opencode-server.log"), "{errors}");
    assert!(dir.path().join("ui.ended").exists());
}

/// OpenCode 2 would open an empty conversation under the id instead.
#[test]
fn a_conversation_opencode_does_not_have_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let opencode = fake_opencode(dir.path(), ANNOUNCING);
    let port = api(&[(404, "{}"), (200, r#"{"status":"completed"}"#), (404, "{}")]);

    let output = session(dir.path(), &opencode, port, &["--session", "ses_1"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(errors(&output).contains("no conversation ses_1"));
    assert!(!dir.path().join("ui.args").exists());
    assert!(dir.path().join("server.stopped").exists());
}

#[test]
fn a_session_without_a_password_starts_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let opencode = fake_opencode(dir.path(), ANNOUNCING);

    let output = session(dir.path(), &opencode, 41731, &[])
        .env_remove("OPENCODE_PASSWORD")
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    assert!(errors(&output).contains("OPENCODE_PASSWORD"));
    assert!(!dir.path().join("server.args").exists());
}
