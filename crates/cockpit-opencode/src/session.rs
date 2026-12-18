//! What an OpenCode 2 session runs in its terminal (#1492):
//! `torlek-opencode-bridge session …`. OpenCode 2's terminal UI is a client: alone, it
//! shares one background service with every other OpenCode, and with `--standalone` its
//! server's port and password are its own secret. So this starts the session's private
//! server (`opencode serve --stdio`) on the launch's port and password, then the terminal UI
//! against it, and exits with the UI's status.
//!
//! The server lives exactly as long as this process: `--stdio` makes it stop when its
//! standard input closes, which also happens when this process is killed, and removes the
//! password from the environment of the tools it runs. Its output goes to [`LOG_FILE`] in
//! the session's folder: the terminal is the UI's.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use cockpit_provider_api::ConversationId;

use crate::server::ConversationState;
use crate::{Generation, SERVER_HOSTNAME, Server};

/// The word that makes `torlek-opencode-bridge` run a session.
pub const SESSION_COMMAND: &str = "session";

pub const LOG_FILE: &str = "opencode-server.log";

/// How long the server may take to listen.
const START_DEADLINE: Duration = Duration::from_secs(30);
/// How long the server may take to stop once its standard input closed.
const STOP_DEADLINE: Duration = Duration::from_secs(5);

const USAGE: &str = "usage: torlek-opencode-bridge session --opencode <program> --log <file> \
                     --port <port> --hostname 127.0.0.1 [<opencode argument>…]";

/// The words after `torlek-opencode-bridge` that run `opencode` as a session; the terminal
/// UI's own arguments follow them.
pub(crate) fn arguments(
    opencode: &Path,
    session_dir: &Path,
    server_words: [OsString; 4],
) -> Vec<OsString> {
    let mut arguments: Vec<OsString> = vec![
        SESSION_COMMAND.into(),
        "--opencode".into(),
        opencode.into(),
        "--log".into(),
        session_dir.join(LOG_FILE).into(),
    ];
    arguments.extend(server_words);
    arguments
}

struct Options {
    opencode: PathBuf,
    log: PathBuf,
    port: u16,
    ui_arguments: Vec<OsString>,
}

impl Options {
    fn parse(arguments: &[OsString]) -> Option<Options> {
        let [
            opencode_flag,
            opencode,
            log_flag,
            log,
            port_flag,
            port,
            hostname_flag,
            hostname,
            ui_arguments @ ..,
        ] = arguments
        else {
            return None;
        };
        let flags = [opencode_flag, log_flag, port_flag, hostname_flag];
        if flags != ["--opencode", "--log", "--port", "--hostname"] || hostname != SERVER_HOSTNAME {
            return None;
        }
        Some(Options {
            opencode: opencode.into(),
            log: log.into(),
            port: port.to_str()?.parse().ok()?,
            ui_arguments: ui_arguments.to_vec(),
        })
    }

    /// The conversation the terminal UI resumes.
    fn resumed(&self) -> Result<Option<ConversationId>, String> {
        let [flag, id, ..] = &self.ui_arguments[..] else {
            return Ok(None);
        };
        if flag != "--session" {
            return Ok(None);
        }
        ConversationId::new(id.to_string_lossy())
            .map(Some)
            .map_err(|error| error.to_string())
    }
}

/// Runs the session `arguments` describe, those after [`SESSION_COMMAND`], with the server's
/// password in `OPENCODE_PASSWORD`.
pub fn run(arguments: &[OsString]) -> Result<ExitCode, String> {
    let options = Options::parse(arguments).ok_or(USAGE)?;
    let password = std::env::var("OPENCODE_PASSWORD")
        .ok()
        .filter(|password| !password.is_empty())
        .ok_or("OPENCODE_PASSWORD holds no password for the session's server")?;
    // Appended to, so a restart keeps the output of the launch before it.
    let log = File::options()
        .create(true)
        .append(true)
        .open(&options.log)
        .map_err(|error| format!("cannot open {}: {error}", options.log.display()))?;
    let mut server = start_server(&options, &log)?;
    let client = Server::new(Generation::Two, options.port, password);
    let status = wait_until_listening(&options, &mut server, log)
        .and_then(|()| match options.resumed()? {
            Some(conversation) => wait_for_conversation(&client, &conversation),
            None => Ok(()),
        })
        .and_then(|()| {
            Command::new(&options.opencode)
                .args([OsStr::new("--server"), OsStr::new(&address(options.port))])
                .args(&options.ui_arguments)
                .status()
                .map_err(|error| format!("cannot run {}: {error}", options.opencode.display()))
        });
    stop(server);
    Ok(status?
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from))
}

fn address(port: u16) -> String {
    format!("http://{SERVER_HOSTNAME}:{port}")
}

fn start_server(options: &Options, log: &File) -> Result<Child, String> {
    let errors = log
        .try_clone()
        .map_err(|error| format!("cannot share the log: {error}"))?;
    Command::new(&options.opencode)
        .args(["serve", "--stdio", "--hostname", SERVER_HOSTNAME, "--port"])
        .arg(options.port.to_string())
        // A group of its own, so `stop` reaches a wrapper's children too.
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(errors)
        .spawn()
        .map_err(|error| format!("cannot run {}: {error}", options.opencode.display()))
}

/// Waits for the address the server prints once it listens. Only then is the port this
/// server's, so the password never goes to another program that took the port first.
fn wait_until_listening(options: &Options, server: &mut Child, log: File) -> Result<(), String> {
    let stdout = server.stdout.take().ok_or("the server has no output")?;
    let expected = address(options.port);
    let output = format!("its output is in {}", options.log.display());
    match announced_address(stdout, log).recv_timeout(START_DEADLINE) {
        Ok(announced) if announced == expected => Ok(()),
        Ok(announced) => Err(format!(
            "OpenCode's server listens on {announced}, not on {expected}; {output}"
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(format!(
            "OpenCode's server ended before it listened; {output}"
        )),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "OpenCode's server did not listen within {} s; {output}",
            START_DEADLINE.as_secs()
        )),
    }
}

/// The `url` of the first `{"url": …}` line in `stdout`, which is copied to `log` until it
/// ends, so the server never blocks on it.
fn announced_address(stdout: ChildStdout, mut log: File) -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut sender = Some(sender);
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { return };
            let _ = writeln!(log, "{line}");
            let url = serde_json::from_str::<serde_json::Value>(&line)
                .ok()
                .and_then(|value| value.get("url")?.as_str().map(str::to_owned));
            if let Some(url) = url
                && let Some(sender) = sender.take()
            {
                let _ = sender.send(url);
            }
        }
    });
    receiver
}

/// Waits until the server knows `conversation`. OpenCode 2's `--session` would open an empty
/// conversation under an id it does not know, so an unknown one is refused here.
fn wait_for_conversation(server: &Server, conversation: &ConversationId) -> Result<(), String> {
    let mut is_announced = false;
    loop {
        match server
            .conversation(conversation)
            .map_err(|error| error.to_string())?
        {
            ConversationState::Ready => return Ok(()),
            ConversationState::Unknown => {
                return Err(format!(
                    "OpenCode has no conversation {}",
                    conversation.as_str()
                ));
            }
            ConversationState::Pending if !is_announced => {
                is_announced = true;
                println!("Waiting for OpenCode to convert its earlier conversations…");
            }
            ConversationState::Pending => {}
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Closes the server's standard input, which stops it, and kills its process group when it
/// has not stopped by [`STOP_DEADLINE`].
fn stop(mut server: Child) {
    drop(server.stdin.take());
    let ends_at = Instant::now() + STOP_DEADLINE;
    while Instant::now() < ends_at {
        if let Ok(Some(_)) = server.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let group = rustix::process::Pid::from_child(&server);
    let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    let _ = server.wait();
}
