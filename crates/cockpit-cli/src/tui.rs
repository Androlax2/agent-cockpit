//! `cockpit tui`: asks the daemon for the manager session (a column running `cockpit-tui`
//! and a viewer beside it, where CMD+V runs `cockpit session paste-image`, #848) and attaches
//! this terminal to it. The CLI resolves the socket, the
//! profile and its state directory so the TUI needs no configuration of its own (crate graph:
//! tui -> client/protocol/diagnostics only).

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cockpit_protocol::{Command, Reply};

use crate::daemon::{CONTROL_DEADLINE, fail, request, unexpected};

const TUI_BINARY: &str = "torlek-tui";

pub(crate) fn run(arguments: &[OsString]) -> Result<ExitCode, String> {
    if arguments == ["--version"] {
        let tui = match crate::profile::sibling_program(TUI_BINARY) {
            Ok(tui) => tui,
            Err(problem) => return Ok(fail(&problem)),
        };
        let error = std::process::Command::new(&tui).arg("--version").exec();
        return Ok(fail(&format!("cannot run {}: {error}", tui.display())));
    }
    if let Some(extra) = arguments.first() {
        return Err(format!("unknown argument {}", extra.to_string_lossy()));
    }
    let command = match manager_open() {
        Ok(command) => command,
        Err(code) => return Ok(code),
    };
    let reply = match request(command, CONTROL_DEADLINE) {
        Ok(reply) => reply,
        Err(code) => return Ok(code),
    };
    let Reply::Manager { attach, .. } = reply else {
        return Ok(unexpected(&reply));
    };
    let Some((program, rest)) = attach.split_first() else {
        return Ok(fail("the daemon answered no command to attach with"));
    };
    let error = std::process::Command::new(program).args(rest).exec();
    Ok(fail(&format!("cannot run {program}: {error}")))
}

fn manager_open() -> Result<Command, ExitCode> {
    let tui =
        utf8(&crate::profile::sibling_program(TUI_BINARY).map_err(|problem| fail(&problem))?)?;
    let socket = crate::agent::socket_dir()?.join(cockpit_config::DAEMON_SOCKET);
    let environment = crate::profile::environment();
    let home = environment
        .home_dir()
        .map_err(|error| fail(&error.to_string()))?;
    let state_dir = cockpit_config::Layout::resolve(&environment, &home)
        .state_dir
        .value;
    let dir = std::env::current_dir()
        .map_err(|error| fail(&format!("cannot read the working directory: {error}")))?;
    let installed = installed_torlek(&home).map_err(|problem| fail(&problem))?;
    Ok(Command::ManagerOpen {
        dir: utf8(&dir)?,
        column: vec![
            tui.clone(),
            "--column".to_owned(),
            "--socket".to_owned(),
            utf8(&socket)?,
            "--profile".to_owned(),
            environment.profile.value.name().to_owned(),
            "--state-dir".to_owned(),
            utf8(&state_dir)?,
            "--torlek".to_owned(),
            utf8(&installed)?,
        ],
        viewer: vec![tui, "--viewer".to_owned()],
        image_paste: vec![
            utf8(&crate::profile::this_program().map_err(|problem| fail(&problem))?)?,
            "--profile".to_owned(),
            environment.profile.value.name().to_owned(),
            "session".to_owned(),
            "paste-image".to_owned(),
        ],
    })
}

/// The `torlek` the column asks about the installed release (#1497): the README layout's
/// link when it reaches this program, so an install that repoints it is followed; otherwise
/// this program's path, which a package replaces in place.
fn installed_torlek(home: &Path) -> Result<PathBuf, String> {
    let program = crate::profile::this_program()?;
    let link = home.join(".local/bin/torlek");
    let is_linked_here = link
        .canonicalize()
        .ok()
        .zip(program.canonicalize().ok())
        .is_some_and(|(linked, running)| linked == running);
    Ok(if is_linked_here { link } else { program })
}

fn utf8(path: &Path) -> Result<String, ExitCode> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| fail(&format!("{}: not UTF-8", path.display())))
}
