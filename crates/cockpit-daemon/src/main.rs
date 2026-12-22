//! `torlek-daemon`: this user's one Torlek daemon per profile (report 03, #196).
//! `--foreground` also prints the log to stderr; `--profile NAME` selects the profile, as
//! `$TORLEK_PROFILE` does. It prints `ready <socket>` on stdout once it accepts requests.
//! `backup FILE` and `restore FILE` copy the profile's state database while no daemon runs,
//! for `torlek upgrade` (#1497).

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cockpit_daemon::{
    RUN_LEADER_FLAG, SESSION_TICK, SUDO_ASKPASS_FLAG, Serve, StartError, back_up_state,
    own_profile, own_program, restore_state, run_sudo_askpass, serve,
};

const USAGE: &str = "usage: torlek-daemon [--foreground] [--profile NAME]
       torlek-daemon backup FILE [--profile NAME]
       torlek-daemon restore FILE [--profile NAME]";

fn main() -> ExitCode {
    let mut raw_arguments = std::env::args_os().skip(1);
    // The daemon starts itself in this mode as the session leader of each approved run.
    match raw_arguments.next() {
        Some(flag) if flag == RUN_LEADER_FLAG => {
            return cockpit_processes::run_session_leader(&raw_arguments.collect::<Vec<_>>());
        }
        // sudo runs the daemon's program in this mode, through a run's askpass launcher.
        Some(flag) if flag == SUDO_ASKPASS_FLAG => {
            return run_sudo_askpass(&raw_arguments.collect::<Vec<_>>());
        }
        _ => {}
    }
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some(arguments) = parse(&arguments) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(arguments) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("torlek-daemon: {error}");
            ExitCode::FAILURE
        }
    }
}

enum Verb<'a> {
    Serve { foreground: bool },
    Backup { destination: &'a Path },
    Restore { backup: &'a Path },
}

struct Arguments<'a> {
    verb: Verb<'a>,
    profile: Option<&'a str>,
}

/// `backup FILE` or `restore FILE` first; then each flag at most once, in any order.
fn parse(words: &[String]) -> Option<Arguments<'_>> {
    let (mut verb, flags) = match words {
        [name, file, flags @ ..] if name == "backup" => {
            let destination = Path::new(file);
            (Verb::Backup { destination }, flags)
        }
        [name, file, flags @ ..] if name == "restore" => {
            let backup = Path::new(file);
            (Verb::Restore { backup }, flags)
        }
        flags => (Verb::Serve { foreground: false }, flags),
    };
    let mut profile = None;
    let mut flags = flags.iter();
    while let Some(flag) = flags.next() {
        match (flag.as_str(), &mut verb) {
            ("--foreground", Verb::Serve { foreground }) if !*foreground => *foreground = true,
            ("--profile", _) if profile.is_none() => profile = Some(flags.next()?.as_str()),
            _ => return None,
        }
    }
    Some(Arguments { verb, profile })
}

fn run(arguments: Arguments<'_>) -> Result<(), StartError> {
    let profile = own_profile(arguments.profile)?;
    match arguments.verb {
        Verb::Serve { foreground } => serve(Serve {
            profile,
            foreground,
            programs_dir: programs_dir()?,
            session_tick: SESSION_TICK,
            idle_sleep_after: None,
        }),
        Verb::Backup { destination } => back_up_state(profile, destination),
        Verb::Restore { backup } => restore_state(profile, backup),
    }
}

/// The directory this program is installed in.
fn programs_dir() -> Result<PathBuf, StartError> {
    Ok(own_program()?
        .parent()
        .expect("the daemon's program is a file in a directory")
        .to_path_buf())
}
