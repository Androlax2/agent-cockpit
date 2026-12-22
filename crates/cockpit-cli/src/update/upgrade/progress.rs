//! `upgrade.json` (#1497): what the last `torlek upgrade` did, step by step, in the profile's
//! state directory. The upgrade writes it from its own unit; `torlek update status` reads it
//! for the TUI, which so follows an upgrade across the daemon's restart and its own.

use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use serde_json::{Value, json};

pub(super) const PROGRESS_FILE: &str = "upgrade.json";
pub(super) const ALREADY_RUNNING: &str = "an upgrade is already running";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Download,
    Check,
    Unpack,
    Stop,
    BackUp,
    Switch,
    Install,
    Answer,
    RollBack,
}

impl Step {
    /// The step as `upgrade.json` names it: the release that reads the file may be another
    /// than the one that wrote it, so a name is never changed.
    fn name(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::Check => "check",
            Self::Unpack => "unpack",
            Self::Stop => "stop",
            Self::BackUp => "back-up",
            Self::Switch => "switch",
            Self::Install => "install",
            Self::Answer => "answer",
            Self::RollBack => "roll-back",
        }
    }

    pub(super) fn describe(self) -> &'static str {
        match self {
            Self::Download => "downloading the release's installer",
            Self::Check => "checking the installer against SHA256SUMS",
            Self::Unpack => "downloading, checking and unpacking the release",
            Self::Stop => "stopping the daemon",
            Self::BackUp => "backing up the state database",
            Self::Switch => "switching torlek to the new release",
            Self::Install => "installing the new daemon",
            Self::Answer => "waiting for the new daemon to answer",
            Self::RollBack => "going back to the previous release",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Running,
    Upgraded,
    /// `recovery` holds the owner's commands when the previous release is not back in place;
    /// empty when it is installed and running.
    Failed {
        problem: String,
        recovery: Vec<String>,
    },
}

/// One upgrade, as last written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Progress {
    pub(super) from: String,
    pub(super) to: String,
    pub(super) step: Step,
    pub(super) outcome: Outcome,
    /// What brings the previous release back if this upgrade dies at this step.
    pub(super) if_interrupted: Vec<String>,
}

impl Progress {
    fn to_value(&self) -> Value {
        let (state, problem, recovery) = match &self.outcome {
            Outcome::Running => ("running", None, &self.if_interrupted),
            Outcome::Upgraded => ("upgraded", None, &Vec::new()),
            Outcome::Failed { problem, recovery } => ("failed", Some(problem), recovery),
        };
        json!({
            "from": self.from,
            "to": self.to,
            "state": state,
            "step": self.step.name(),
            "doing": self.step.describe(),
            "problem": problem,
            "recovery": recovery,
        })
    }

    pub(super) fn save(&self, path: &Path) -> Result<(), String> {
        save(path, &self.to_value())
    }
}

/// Written by whoever holds the lock, and renamed into place, so a reader never sees half a
/// file.
pub(super) fn save(path: &Path, progress: &Value) -> Result<(), String> {
    let named = |error: std::io::Error| format!("{}: {error}", path.display());
    let partial = path.with_extension("json.new");
    fs::write(&partial, format!("{progress:#}\n")).map_err(named)?;
    fs::rename(&partial, path).map_err(named)
}

/// Whether it ended without a release's daemon back in place: `recovery` holds the commands.
pub(super) fn is_unresolved(progress: &Value) -> bool {
    progress["state"] != "running"
        && progress["recovery"]
            .as_array()
            .is_some_and(|commands| !commands.is_empty())
}

/// The last upgrade as `torlek update status` shows it, `None` when there was none. An upgrade
/// that says it runs while nothing holds `lock` was cut short: its state is `interrupted`, and
/// `recovery` holds what it had recorded for that.
pub(super) fn read(path: &Path, lock: &Path) -> Result<Option<Value>, String> {
    let Some(progress) = parse(path)? else {
        return Ok(None);
    };
    if progress["state"] != "running" || is_locked(lock)? {
        return Ok(Some(progress));
    }
    // It may have ended between the read and the look at the lock.
    let Some(mut progress) = parse(path)? else {
        return Ok(None);
    };
    if progress["state"] == "running" {
        progress["state"] = json!("interrupted");
    }
    Ok(Some(progress))
}

fn parse(path: &Path) -> Result<Option<Value>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let progress: Value = serde_json::from_str(&text)
        .map_err(|error| format!("{}: not JSON: {error}", path.display()))?;
    let is_text = |name: &str| progress[name].is_string();
    if !["from", "to", "state", "step", "doing"]
        .into_iter()
        .all(is_text)
        || !progress["recovery"].is_array()
    {
        return Err(format!(
            "{}: not an upgrade's progress; delete the file",
            path.display()
        ));
    }
    Ok(Some(progress))
}

/// Whether an upgrade holds `lock`.
pub(super) fn is_locked(lock: &Path) -> Result<bool, String> {
    let file = match File::open(lock) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("{}: {error}", lock.display())),
    };
    match file.try_lock_shared() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(format!("{}: {error}", lock.display())),
    }
}

/// The one upgrade of this user's installation, until the file is dropped: every profile's
/// upgrade repoints the same link.
pub(super) fn lock(path: &Path) -> Result<File, String> {
    let named = |error: std::io::Error| format!("{}: {error}", path.display());
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(named)?;
    // A reader holds it for an instant while it looks: tried again before giving up.
    const ATTEMPTS: u32 = 10;
    for _ in 0..ATTEMPTS {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(TryLockError::Error(error)) => return Err(named(error)),
        }
    }
    Err(ALREADY_RUNNING.to_owned())
}

/// Creates `directory` for the owner alone.
pub(super) fn create_private(directory: &Path) -> Result<(), String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .map_err(|error| format!("{}: {error}", directory.display()))
}
