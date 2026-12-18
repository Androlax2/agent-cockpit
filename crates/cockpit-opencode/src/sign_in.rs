use rustix::process::{Pid, Signal, WaitId, WaitIdOptions};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cockpit_provider_api::{SignIn, SignInStatus};

use crate::Generation;

/// Whether the listing names a credential; `None` when it is not one this adapter knows.
type ReadListing = fn(&str) -> Option<bool>;

impl crate::OpenCode {
    /// Probe the harness's local credentials, giving up after `deadline`. No model request
    /// or login is started; raw output never escapes this adapter.
    pub fn sign_in_within(&self, deadline: Duration) -> SignIn {
        let unknown = |reason: String| {
            SignIn::unknown(
                reason,
                "run `opencode auth list` in a terminal and check its result",
            )
        };
        let (arguments, is_signed_in): (&[&str], ReadListing) = match self.generation() {
            Generation::One => (&["auth", "list"], credential_counts),
            // Without `--standalone` it would start the background service every other
            // OpenCode shares, and leave it running.
            Generation::Two => (
                &["auth", "list", "--standalone", "--format", "json"],
                has_connection,
            ),
        };
        let output = match status_output(&self.program, arguments, deadline) {
            Ok(output) => output,
            Err(reason) => return unknown(reason),
        };
        if !output.status.success() {
            return unknown("`opencode auth list` failed".to_owned());
        }
        let Ok(stdout) = std::str::from_utf8(&output.stdout) else {
            return unknown("`opencode auth list` returned unreadable output".to_owned());
        };
        let Some(signed_in) = is_signed_in(stdout) else {
            return unknown(
                "`opencode auth list` did not report recognized credentials".to_owned(),
            );
        };
        SignIn {
            status: if signed_in {
                SignInStatus::SignedIn
            } else {
                SignInStatus::NotSignedIn { next: "run `opencode auth login` to connect a provider, or select a credential-free model in OpenCode".to_owned() }
            },
            provenance: cockpit_provider_api::Provenance::Discovered,
        }
    }
}

/// OpenCode 2's `[{"id", "name", "connections": [{"type": "credential" | "env", …}]}]`: an
/// integration is listed for each saved credential or environment key it found.
fn has_connection(output: &str) -> Option<bool> {
    let listed: serde_json::Value = serde_json::from_str(output).ok()?;
    let mut has_any = false;
    for integration in listed.as_array()? {
        has_any |= !integration.get("connections")?.as_array()?.is_empty();
    }
    Some(has_any)
}

// v1.19.5's providers.list prints counts for saved credentials and then environment
// credentials. Do not infer authentication from paths or arbitrary provider-name lines.
fn credential_counts(output: &str) -> Option<bool> {
    let mut plain = String::new();
    let mut characters = output.chars();
    while let Some(character) = characters.next() {
        if character == '\u{1b}' {
            if characters.next()? != '[' {
                return None;
            }
            characters.find(|c| ('@'..='~').contains(c))?;
        } else {
            plain.push(character);
        }
    }
    let mut credentials = None;
    let mut environment = None;
    for line in plain.lines() {
        let Some(summary) = line.trim().strip_prefix('└') else {
            continue;
        };
        let (count, kind) = summary.trim().split_once(' ')?;
        let count = count.parse::<usize>().ok()?;
        let slot = match kind.trim() {
            "credentials" => &mut credentials,
            "environment variable" | "environment variables" => &mut environment,
            _ => return None,
        };
        if slot.replace(count).is_some() {
            return None;
        }
    }
    Some(credentials? > 0 || environment.unwrap_or(0) > 0)
}

/// Capture a status command without retaining more than 64 KiB per stream. Socket pairs
/// make reads nonblocking, so an inherited pipe cannot strand a reader thread after timeout.
fn status_output(
    program: &Path,
    arguments: &[&str],
    deadline: Duration,
) -> Result<std::process::Output, String> {
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    let pair = || {
        let (read, write) = UnixStream::pair().map_err(|_| "cannot create output pipe")?;
        read.set_nonblocking(true)
            .map_err(|_| "cannot configure output pipe")?;
        Ok::<_, String>((read, Stdio::from(OwnedFd::from(write))))
    };
    let (mut stdout, out) = pair()?;
    let (mut stderr, err) = pair()?;
    let mut child = Command::new(program)
        .args(arguments)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(|_| "cannot run the status command".to_owned())?;
    let pid = Pid::from_child(&child);
    let ends_at = Instant::now() + deadline;
    let result = (|| {
        let mut output = Vec::new();
        let mut error = Vec::new();
        loop {
            let out_done = read_status_pipe(&mut stdout, &mut output)?;
            let err_done = read_status_pipe(&mut stderr, &mut error)?;
            // Keep the leader waitable until group cleanup, so its pid cannot be reused
            // when a wrapper exits before its descendants close the output streams.
            let exited = rustix::process::waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT,
            )
            .map_err(|_| "cannot wait for the status command")?
            .is_some();
            if exited && out_done && err_done {
                return Ok((output, error));
            }
            if Instant::now() >= ends_at {
                return Err(format!(
                    "status command did not answer within {} ms",
                    deadline.as_millis()
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    })();
    // Status commands own no long-lived workers, including after a successful answer.
    let cleanup = rustix::process::kill_process_group(pid, Signal::KILL);
    if cleanup.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|_| "cannot reap the status command")?;
    match cleanup {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        Err(_) => return Err("cannot stop the status command's process group".to_owned()),
    }
    let (stdout, stderr) = result?;
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

fn read_status_pipe(pipe: &mut impl Read, bytes: &mut Vec<u8>) -> Result<bool, String> {
    let mut buffer = [0; 4096];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(count) => {
                if bytes.len() + count > 64 * 1024 {
                    return Err("status command output exceeded 64 KiB".to_owned());
                }
                bytes.extend_from_slice(&buffer[..count]);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("cannot read the status command output".to_owned()),
        }
    }
}
