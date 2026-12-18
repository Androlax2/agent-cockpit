//! `cockpit-opencode-bridge <cockpit program>`: the in-sandbox bridge Cockpit's OpenCode
//! plugin runs for each event it forwards. It reads the event on standard input, normalizes
//! it and reports the agent's state, from the OpenCode session the event names, with
//! `cockpit agent report`, which carries the launch token and finds the agent socket.
//!
//! It exits 1 on any failure and prints nothing on standard output; the plugin ignores both,
//! so OpenCode never stalls on Cockpit. `cockpit-opencode-bridge --version` is the daemon's
//! start check that the bridge runs on this machine; the plugin never passes it.
//!
//! `torlek-opencode-bridge session …` is what an OpenCode 2 session runs in its terminal
//! ([`cockpit_opencode::session`]).

use std::io::Read;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use cockpit_opencode::{events, session};

/// How long one report may take before the bridge gives up on it.
const REPORT_DEADLINE: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let outcome = match arguments.split_first() {
        Some((word, rest)) if word == session::SESSION_COMMAND => session::run(rest),
        _ => forward(arguments).map(|()| ExitCode::SUCCESS),
    };
    match outcome {
        Ok(code) => code,
        Err(reason) => {
            eprintln!("torlek-opencode-bridge: {reason}");
            ExitCode::FAILURE
        }
    }
}

fn forward(arguments: Vec<std::ffi::OsString>) -> Result<(), String> {
    let mut arguments = arguments.into_iter();
    let (Some(cockpit), None) = (arguments.next(), arguments.next()) else {
        return Err(
            "usage: torlek-opencode-bridge <torlek program> | session … | --version".to_owned(),
        );
    };
    if cockpit == cockpit_opencode::BRIDGE_VERSION_FLAG {
        println!("{}", cockpit_opencode::bridge_version_line());
        return Ok(());
    }
    let mut event = String::new();
    std::io::stdin()
        .read_to_string(&mut event)
        .map_err(|error| format!("cannot read the event: {error}"))?;
    let event = events::normalize(&event).map_err(|error| error.to_string())?;
    let Some(report) = events::bridge_arguments(&event) else {
        return Ok(());
    };
    let mut child = Command::new(&cockpit)
        .args(&report)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot run {}: {error}", cockpit.to_string_lossy()))?;
    // The plugin runs one bridge at a time, so a report that never ends would hold back
    // every later event.
    let ends_at = Instant::now() + REPORT_DEADLINE;
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| format!("cannot wait for `torlek`: {error}"))?
        {
            break status;
        }
        if Instant::now() > ends_at {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "`torlek {}` did not end within {} ms",
                report.join(" "),
                REPORT_DEADLINE.as_millis()
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        return Err(format!("`torlek {}` failed ({status})", report.join(" ")));
    }
    Ok(())
}
