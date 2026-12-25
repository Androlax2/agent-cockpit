//! `torlek upgrade` (#1497): replaces the installed release with the newer one `torlek update`
//! knows, and puts the old one back when the new daemon does not answer. The target release's
//! own `install.sh` downloads, checks and unpacks it; this module checks that script, and
//! around it backs up the state database, repoints the link and reinstalls the daemon
//! (`docs/decisions/2026-12-22-1497-upgrade-verb.md`).
//!
//! `torlek upgrade VERSION` starts itself again as a transient systemd user unit with
//! `--foreground`, which does the work: the unit outlives the daemon it stops and the TUI or
//! terminal it was asked from.

mod progress;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use cockpit_config::Profile;
use cockpit_protocol::{Command as Request, Reply, VersionReportView};
use serde_json::{Value, json};

use super::release::{Installed, Offer};
use super::{Installation, REPOSITORY_URL, find_installation, now, state, unsupported_route};
use crate::daemon::{fail, utf8_words};
use crate::daemon_install::{installed_unit_variables, utf8};
use crate::installations::{ServiceManager, profile_of_unit};
use progress::{Outcome, PROGRESS_FILE, Progress, Step};

const REPOSITORY: &str = "Androlax2/agent-cockpit";
const INSTALLER: &str = "install.sh";
const CHECKSUMS: &str = "SHA256SUMS";
const LOCK_FILE: &str = ".upgrade.lock";
/// In the state directory: the installer while it runs, and the last upgrade's backup.
const WORK_DIR: &str = "upgrade";
const BACKUP_PREFIX: &str = "before-";

/// What `curl` and `gh` may need of the owner's shell; the daemon's unit has none of it.
const DOWNLOAD_VARIABLES: [&str; 13] = [
    "http_proxy",
    "https_proxy",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
    "CURL_CA_BUNDLE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_CONFIG_DIR",
];

/// All of the steps before the daemon's stop, downloads included: one that stalls would hold
/// the lock for good.
const BEFORE_STOP_DEADLINE: Duration = Duration::from_secs(30 * 60);
/// How long a started daemon may take to answer: it restores its sessions first.
const ANSWER_DEADLINE: Duration = Duration::from_secs(120);
/// Overrides [`ANSWER_DEADLINE`]; whole seconds, at least one.
const ANSWER_VARIABLE: &str = "TORLEK_UPGRADE_WAIT_SECONDS";
const ANSWER_PAUSE: Duration = Duration::from_secs(1);
const REPORT_DEADLINE: Duration = Duration::from_secs(10);

/// How long the upgrade's unit may take to record that it began.
const BEGIN_DEADLINE: Duration = Duration::from_secs(10);
const BEGIN_PAUSE: Duration = Duration::from_millis(50);

pub(crate) fn run(arguments: &[OsString]) -> Result<ExitCode, String> {
    let (is_foreground, version) = match utf8_words(arguments)?[..] {
        [] => (false, None),
        ["--foreground", version] => (true, Some(version)),
        [version] if !version.starts_with('-') => (false, Some(version)),
        ref words => return Err(format!("unknown upgrade argument {}", words.join(" "))),
    };
    // Stops an accident, not an agent: it can unset the variables this reads. The sandbox is
    // what keeps a session from the installation.
    if crate::agent::is_in_a_session() {
        return Ok(fail(
            "an upgrade is the owner's alone: run it from your own terminal or `torlek tui`, not \
             from a session",
        ));
    }
    let done = match version {
        None => describe(),
        Some(version) if is_foreground => upgrade_alone(version),
        Some(version) => plan(version).and_then(|plan| start(&plan)),
    };
    Ok(done.map_or_else(|problem| fail(&problem), |()| ExitCode::SUCCESS))
}

/// The last upgrade for `torlek update status`, as untrusted text: the file is one anything of
/// the owner's can write. A failure is left out once it is about a release that is neither
/// installed nor on offer, unless the owner still has commands to run.
pub(super) fn status(installation: &Installation) -> Result<Option<Value>, String> {
    let Some(mut last) = progress::read(&progress_path(installation)?, &lock_path(installation))?
    else {
        return Ok(None);
    };
    // A lock that is held is of an upgrade that has just begun, which owns the file now.
    if progress::is_unresolved(&last)
        && a_sound_daemon_answers(installation)?
        && let Ok(_lock) = progress::lock(&lock_path(installation))
        && let Some(settled) = settle(installation)?
    {
        last = settled;
    }
    // An unreadable `update.json` is reported by whoever asks for the offer.
    let offer = known_offer(installation)
        .ok()
        .map(|offer| offer.version.to_string());
    let target = last["to"].as_str().unwrap_or_default();
    let is_current = last["state"] == "running"
        || progress::is_unresolved(&last)
        || target == installation.installed.version.to_string()
        || offer.as_deref() == Some(target)
        || progress::is_refusal_of(&last, offer.as_deref());
    Ok(is_current.then(|| cleaned(last)))
}

/// Whether the installed release's daemon answers, with a schema it knows.
fn a_sound_daemon_answers(installation: &Installation) -> Result<bool, String> {
    let installed = installation.installed.version.to_string();
    Ok(matches!(
        crate::agent::exchange_within(&daemon_socket()?, Request::VersionReport, REPORT_DEADLINE),
        Ok(Reply::VersionReport { report })
            if report.release == installed && crate::version::is_schema_compatible(&report)
    ))
}

/// Records, under the lock, that a broken upgrade needs its recovery commands no more, once a
/// sound daemon answers: the owner ran them, or the new daemon came up after all. Run later,
/// the database restore among them would drop everything done since.
fn settle(installation: &Installation) -> Result<Option<Value>, String> {
    let path = progress_path(installation)?;
    let Some(mut last) = progress::read_as_holder(&path)? else {
        return Ok(None);
    };
    if progress::is_unresolved(&last) {
        let is_installed = last["to"] == installation.installed.version.to_string();
        last["recovery"] = json!([]);
        last["state"] = json!(if is_installed { "upgraded" } else { "failed" });
        progress::save(&path, &last)?;
    }
    Ok(Some(last))
}

fn cleaned(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(super::release::printable_excerpt(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(cleaned).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, field)| (name, cleaned(field)))
                .collect(),
        ),
        other => other,
    }
}

/// Everything an upgrade touches, resolved and checked before it changes anything.
struct Plan {
    profile: Profile,
    unit: String,
    /// What the daemon's unit holds now.
    unit_text: String,
    from: String,
    to: String,
    old_bundle: PathBuf,
    new_bundle: PathBuf,
    /// `~/.local/bin/torlek`, and what it says now.
    link: PathBuf,
    old_link_target: PathBuf,
    progress: PathBuf,
    lock: PathBuf,
    work_dir: PathBuf,
    backup: PathBuf,
    /// How long a started daemon may take to answer.
    answer_within: Duration,
}

fn installation() -> Result<Installation, String> {
    let installation = find_installation()?
        .ok_or("this torlek is not from a release bundle: update it the way you installed it")?;
    match unsupported_route(&installation) {
        Some(route) => Err(route),
        None => Ok(installation),
    }
}

fn plan(version: &str) -> Result<Plan, String> {
    let manager = ServiceManager::of_this_platform();
    if manager != ServiceManager::Systemd {
        return Err("`torlek upgrade` needs a systemd user manager".to_owned());
    }
    let installation = installation()?;
    let offer = known_offer(&installation)?;
    let to = offer.version.to_string();
    if to != version {
        return Err(format!(
            "{version} is not the newer release on offer, which is {to}: `torlek upgrade {to}`"
        ));
    }
    let library = installation.readme_unpack_dir.clone();
    let link = library
        .ancestors()
        .nth(2)
        .expect("the unpack directory is ~/.local/lib/torlek")
        .join("bin/torlek");
    let old_link_target = fs::read_link(&link).map_err(|error| {
        format!(
            "{} is not the link the archive route makes: {error}",
            link.display()
        )
    })?;
    if link.canonicalize().ok() != installation.prefix.join("bin/torlek").canonicalize().ok() {
        return Err(format!(
            "{} points at {}, not at this torlek ({}): run the upgrade with the installed one",
            link.display(),
            old_link_target.display(),
            installation.prefix.display()
        ));
    }
    let profile = crate::profile::active().value.clone();
    let unit = profile.systemd_unit();
    let unit_path = manager
        .unit_dir(&crate::profile::environment())?
        .join(&unit);
    if profile_of_unit(&unit_path)?.as_ref() != Some(&profile) {
        return Err(format!(
            "no daemon service of profile {profile} is installed: run `{} daemon install` first",
            crate::profile::command()
        ));
    }
    let unit_text = fs::read_to_string(&unit_path)
        .map_err(|error| format!("{}: {error}", unit_path.display()))?;
    let work_dir = state_dir(&installation)?.join(WORK_DIR);
    Ok(Plan {
        unit,
        unit_text,
        from: installation.installed.version.to_string(),
        backup: work_dir.join(format!("{BACKUP_PREFIX}{to}-{}.db", now())),
        new_bundle: library.join(installation.installed.archive_name(&offer.version)),
        old_bundle: installation.prefix.clone(),
        link,
        old_link_target,
        progress: progress_path(&installation)?,
        lock: lock_path(&installation),
        work_dir,
        profile,
        to,
        answer_within: answer_deadline()?,
    })
}

fn answer_deadline() -> Result<Duration, String> {
    match std::env::var_os(ANSWER_VARIABLE) {
        None => Ok(ANSWER_DEADLINE),
        Some(text) => text
            .to_str()
            .and_then(|seconds| seconds.parse().ok())
            .filter(|seconds| *seconds > 0)
            .map(Duration::from_secs)
            .ok_or_else(|| {
                format!("{ANSWER_VARIABLE} is {text:?}, not a whole number of seconds above 0")
            }),
    }
}

/// The transient unit an upgrade of the active profile runs as.
fn upgrade_unit() -> String {
    format!("upgrade-{}", crate::profile::active().value.systemd_unit())
}

fn known_offer(installation: &Installation) -> Result<Offer, String> {
    state::load(&installation.state_path)?
        .known_offer(&installation.installed)
        .cloned()
        .ok_or_else(|| {
            "no newer release is known: `torlek update check` asks the release list".to_owned()
        })
}

fn state_dir(installation: &Installation) -> Result<&Path, String> {
    installation
        .state_path
        .parent()
        .ok_or_else(|| format!("{}: has no directory", installation.state_path.display()))
}

fn progress_path(installation: &Installation) -> Result<PathBuf, String> {
    Ok(state_dir(installation)?.join(PROGRESS_FILE))
}

fn lock_path(installation: &Installation) -> PathBuf {
    installation.readme_unpack_dir.join(LOCK_FILE)
}

/// `torlek upgrade` alone: the last upgrade, and what one to the release on offer would do.
fn describe() -> Result<(), String> {
    let installation = installation()?;
    if let Some(last) = status(&installation)? {
        let text = |name: &str| last[name].as_str().unwrap_or_default().to_owned();
        outln!(
            "last upgrade, {} to {}: {}, {}",
            text("from"),
            text("to"),
            text("state"),
            text("doing")
        );
        if last["problem"].is_string() {
            outln!("  {}", text("problem"));
        }
        if last["state"] == "running" {
            outln!("  {}", progress::how_to_end(&upgrade_unit()));
        } else {
            print_recovery(&last);
        }
    }
    let offer = known_offer(&installation)?;
    let command = crate::profile::command();
    outln!(
        "`{command} upgrade {version}` replaces {installed} with {version}:\n\
         \x20 downloads it, checks it and unpacks it beside {installed}\n\
         \x20 stops the daemon and backs up the state database\n\
         \x20 switches torlek to it, installs its daemon and waits for that to answer\n\
         running sessions continue on their old bundle; if the new daemon does not answer, \
         {installed} and the database come back",
        version = offer.version,
        installed = installation.installed.version,
    );
    print_alpha_warning(&installation.installed);
    Ok(())
}

fn print_recovery(last: &Value) {
    let commands: Vec<&str> = last["recovery"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !commands.is_empty() {
        outln!(
            "  to bring the previous release back, run this; a `restore` in it drops what \
             changed since the upgrade:\n    {}",
            as_one_command(&commands, "\n    ")
        );
    }
}

/// Each command only after the one before it succeeded: the old daemon must not start on a
/// database whose restore failed.
fn as_one_command<Text: AsRef<str>>(commands: &[Text], line_break: &str) -> String {
    let commands: Vec<&str> = commands.iter().map(AsRef::as_ref).collect();
    commands.join(&format!(" &&{line_break}"))
}

fn print_alpha_warning(installed: &Installed) {
    if installed.channel == super::release::Channel::Alpha {
        outln!(
            "alpha releases may reset your data: read the release notes first (`torlek update`)"
        );
    }
}

/// Whether `torlek upgrade` would start here for the release on offer: `U` in the TUI is
/// offered on it.
pub(super) fn can_start(installation: &Installation) -> bool {
    let is_resolved = matches!(
        status(installation),
        Ok(last) if last.as_ref().is_none_or(|last| !progress::is_unresolved(last))
    );
    is_resolved
        && known_offer(installation)
            .and_then(|offer| plan(&offer.version.to_string()))
            .and_then(|plan| {
                refuse_other_directories(&plan, &installed_unit_variables(&plan.unit_text))
            })
            .is_ok()
}

/// Starts the upgrade in a unit of its own and returns once that has recorded its first step.
fn start(plan: &Plan) -> Result<(), String> {
    // The unit asks both again, with the lock it keeps. Refused here, the owner is told now.
    let lock = progress::lock(&plan.lock)?;
    refuse_unresolved_upgrade(&installation()?)?;
    drop(lock);
    // `daemon install` writes its own environment into the unit. The daemon keeps the one it
    // has: this command may run in another shell, or in the TUI's pane.
    let variables = installed_unit_variables(&plan.unit_text);
    refuse_other_directories(plan, &variables)?;
    let program = utf8(&plan.old_bundle.join("bin/torlek"))?;
    let mut command = Command::new("systemd-run");
    command
        .args(["--user", "--collect", "--quiet"])
        // The name refuses a second start of the same profile's.
        .arg(format!("--unit={}", upgrade_unit()))
        .arg(format!("--description=Upgrade Torlek to {}", plan.to));
    for (name, value) in variables {
        command.arg(format!("--setenv={name}={value}"));
    }
    // By name: a proxy's password or a token must not show in the process list.
    for name in DOWNLOAD_VARIABLES.into_iter().chain([ANSWER_VARIABLE]) {
        if std::env::var_os(name).is_some_and(|value| !value.is_empty()) {
            command.arg(format!("--setenv={name}"));
        }
    }
    command
        .args(["--", &program, "--profile", plan.profile.name()])
        .args(["upgrade", "--foreground", &plan.to]);
    let last_attempt = recorded_attempt(plan)?;
    checked(&mut command)?;
    wait_for_begin(&upgrade_unit(), BEGIN_DEADLINE, BEGIN_PAUSE, || {
        Ok(recorded_attempt(plan)? != last_attempt)
    })?;
    if let Some(problem) = refused_in_its_unit(plan)? {
        return Err(problem);
    }
    outln!(
        "upgrading {} to {} as {}: `torlek tui` shows each step, and `{} upgrade` the last one",
        plan.from,
        plan.to,
        upgrade_unit(),
        crate::profile::command()
    );
    Ok(())
}

fn recorded_attempt(plan: &Plan) -> Result<Option<Value>, String> {
    let last = progress::read(&plan.progress, &plan.lock)?;
    Ok(last.map(|last| last["started_at_ms"].clone()))
}

/// Why the unit refused the upgrade before its first step, as untrusted text like [`status`].
fn refused_in_its_unit(plan: &Plan) -> Result<Option<String>, String> {
    let last = progress::read(&plan.progress, &plan.lock)?;
    Ok(last
        .filter(|last| last["step"] == Step::Start.name())
        .and_then(|last| {
            last["problem"]
                .as_str()
                .map(super::release::printable_excerpt)
        }))
}

/// `systemd-run` answers once the unit exists, not once the upgrade in it began.
fn wait_for_begin(
    unit: &str,
    deadline: Duration,
    pause: Duration,
    mut has_begun: impl FnMut() -> Result<bool, String>,
) -> Result<(), String> {
    let started = Instant::now();
    while !has_begun()? {
        if started.elapsed() >= deadline {
            return Err(format!(
                "{unit} recorded no first step within {} seconds: `journalctl --user -u {unit}` \
                 says why; if it still runs, {}",
                deadline.as_secs(),
                progress::how_to_end(unit)
            ));
        }
        std::thread::sleep(pause);
    }
    Ok(())
}

/// Under the lock: a new attempt would replace the commands that bring the daemon back with
/// its own outcome.
fn refuse_unresolved_upgrade(installation: &Installation) -> Result<(), String> {
    let last = progress::read_as_holder(&progress_path(installation)?)?;
    if !last.as_ref().is_some_and(progress::is_unresolved) {
        return Ok(());
    }
    if a_sound_daemon_answers(installation)? {
        return settle(installation).map(drop);
    }
    Err(format!(
        "the last upgrade left Torlek without its daemon: `{} upgrade` shows the commands that \
         bring it back; run them first",
        crate::profile::command()
    ))
}

/// The daemon's configuration and state must be the ones this command resolves: the backup, the
/// new daemon and the TUI's view of the upgrade would otherwise be about different files.
fn refuse_other_directories(
    plan: &Plan,
    unit_variables: &[(String, String)],
) -> Result<(), String> {
    let home = crate::profile::environment()
        .home_dir()
        .map_err(|error| error.to_string())?;
    for (name, default) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_STATE_HOME", ".local/state"),
    ] {
        let or_default = |value: Option<PathBuf>| value.unwrap_or_else(|| home.join(default));
        let here = or_default(
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
        );
        let daemons = or_default(
            unit_variables
                .iter()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| PathBuf::from(value)),
        );
        if here != daemons {
            return Err(format!(
                "{name} is {} here and {} for the daemon ({}): set it to the daemon's, or run \
                 `{} daemon install` here first",
                here.display(),
                daemons.display(),
                plan.unit,
                crate::profile::command()
            ));
        }
    }
    Ok(())
}

/// Holds the lock before anything is resolved: another upgrade may have just moved the link.
/// Nobody reads what this prints but in the unit's log, so a refusal is recorded too.
fn upgrade_alone(version: &str) -> Result<(), String> {
    let installation = installation()?;
    let progress = progress_path(&installation)?;
    let lock_path = lock_path(&installation);
    let refused = |problem: String, last: Result<Option<Value>, String>| match last
        .and_then(|last| record_refusal(&installation, version, &problem, last))
    {
        Ok(()) => Err(problem),
        Err(also) => Err(format!("{problem}; it could not be recorded: {also}")),
    };
    let lock = match progress::lock(&lock_path) {
        Ok(lock) => lock,
        Err(problem) => return refused(problem, progress::read(&progress, &lock_path)),
    };
    progress::name_holder(&lock, &upgrade_unit())?;
    refuse_unresolved_upgrade(&installation)?;
    match plan(version) {
        Ok(plan) => upgrade(&plan),
        Err(problem) => refused(problem, progress::read_as_holder(&progress)),
    }
}

/// Leaves the file to a `last` upgrade that writes it, or still needs its recovery commands.
fn record_refusal(
    installation: &Installation,
    version: &str,
    problem: &str,
    last: Option<Value>,
) -> Result<(), String> {
    if last.is_some_and(|last| last["state"] == "running" || progress::is_unresolved(&last)) {
        return Ok(());
    }
    let offer = known_offer(installation)
        .ok()
        .map(|offer| offer.version.to_string());
    Progress {
        started_at_ms: chrono::Utc::now().timestamp_millis(),
        from: installation.installed.version.to_string(),
        to: version.to_owned(),
        step: Step::Start,
        outcome: Outcome::Failed {
            problem: problem.to_owned(),
            recovery: Vec::new(),
        },
        if_interrupted: Vec::new(),
    }
    .save_refused(&progress_path(installation)?, offer.as_deref())
}

/// The upgrade itself. An error means the new release is not running; whether the old one is
/// again is in `upgrade.json`, and said here.
fn upgrade(plan: &Plan) -> Result<(), String> {
    let mut journal = Journal::begin(plan)?;
    if let Err(problem) = unpack_beside(plan, &mut journal) {
        return journal.fail(problem, Vec::new());
    }
    let Err(problem) = switch_over(plan, &mut journal) else {
        journal.end(Outcome::Upgraded);
        forget_older_backups(plan);
        return Ok(());
    };
    let failed_at = journal.progress.step;
    let recovery = journal.progress.if_interrupted.clone();
    journal.enter(Step::RollBack);
    let went_back = roll_back(plan, failed_at);
    journal.progress.step = failed_at;
    match went_back {
        Ok(()) => {
            forget_older_backups(plan);
            journal.fail(problem, Vec::new())
        }
        Err(also) => journal.fail(
            format!("{problem}; going back to {} failed too: {also}", plan.from),
            recovery,
        ),
    }
}

/// `upgrade.json` as the upgrade goes, and a line of the unit's log per step.
struct Journal<'plan> {
    plan: &'plan Plan,
    progress: Progress,
}

impl<'plan> Journal<'plan> {
    fn begin(plan: &'plan Plan) -> Result<Self, String> {
        let progress = Progress {
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            from: plan.from.clone(),
            to: plan.to.clone(),
            step: Step::Download,
            outcome: Outcome::Running,
            if_interrupted: Vec::new(),
        };
        // The one write that must succeed: an upgrade nobody can follow does not start.
        progress.save(&plan.progress)?;
        Ok(Self { plan, progress })
    }

    fn enter(&mut self, step: Step) {
        self.progress.step = step;
        // While rolling back, what the failed step recorded still holds.
        if step != Step::RollBack {
            self.progress.if_interrupted = recovery_commands(self.plan, step);
        }
        eprintln!("torlek upgrade: {}", step.describe());
        self.save();
    }

    fn end(&mut self, outcome: Outcome) {
        self.progress.outcome = outcome;
        self.save();
    }

    fn fail(&mut self, problem: String, recovery: Vec<String>) -> Result<(), String> {
        let state = if recovery.is_empty() {
            format!(
                "{} stays installed, its daemon and database as they were",
                self.plan.from
            )
        } else {
            format!(
                "to bring {} back, run:\n  {}",
                self.plan.from,
                as_one_command(&recovery, "\n  ")
            )
        };
        let step = self.progress.step.describe();
        self.end(Outcome::Failed {
            problem: problem.clone(),
            recovery,
        });
        Err(format!(
            "the upgrade failed while {step}: {problem}\n{state}"
        ))
    }

    /// A full disk must not stop an upgrade halfway, or its way back: said in the log only.
    fn save(&self) {
        if let Err(problem) = self.progress.save(&self.plan.progress) {
            eprintln!("torlek upgrade: cannot record the progress: {problem}");
        }
    }
}

/// Nothing here changes the installed release or its daemon.
fn unpack_beside(plan: &Plan, journal: &mut Journal<'_>) -> Result<(), String> {
    let deadline = Instant::now() + BEFORE_STOP_DEADLINE;
    progress::create_private(&plan.work_dir)?;
    let installer = plan.work_dir.join(INSTALLER);
    let sums = plan.work_dir.join(CHECKSUMS);
    download(plan, CHECKSUMS, &sums, deadline)?;
    download(plan, INSTALLER, &installer, deadline)?;
    journal.enter(Step::Check);
    check_installer(plan, &installer, &sums, deadline)?;
    journal.enter(Step::Unpack);
    checked_by(
        deadline,
        Command::new("sh")
            .arg(&installer)
            .args(["--version", &format!("v{}", plan.to), "--no-link"])
            .env_remove("TORLEK_INSTALL_ORIGIN"),
    )?;
    // Run once before the daemon stops: a bundle this machine cannot run fails here.
    let version = checked_by(
        deadline,
        Command::new(plan.new_bundle.join("bin/torlek")).arg("version"),
    )?;
    if !version.starts_with(&format!("torlek {} ", plan.to)) {
        return Err(format!(
            "{} is not {}: it says {:?}",
            plan.new_bundle.display(),
            plan.to,
            version.trim()
        ));
    }
    Ok(())
}

fn download(plan: &Plan, name: &str, to: &Path, deadline: Instant) -> Result<(), String> {
    checked_by(
        deadline,
        Command::new("curl")
            .args(["--proto", "=https", "--proto-redir", "=https", "--tlsv1.2"])
            .args(["--fail", "--silent", "--show-error", "--location"])
            .args(["--retry", "3", "--max-time", "60", "--output"])
            .arg(to)
            .arg(format!(
                "{REPOSITORY_URL}/releases/download/v{}/{name}",
                plan.to
            )),
    )
    .map(drop)
}

/// Against `SHA256SUMS`, and like `install.sh` does for the archive, against its build
/// provenance when a logged-in `gh` can.
fn check_installer(
    plan: &Plan,
    installer: &Path,
    sums: &Path,
    deadline: Instant,
) -> Result<(), String> {
    let listed =
        fs::read_to_string(sums).map_err(|error| format!("{}: {error}", sums.display()))?;
    let expected = listed_checksum(&listed, INSTALLER)?;
    let printed = checked(Command::new("sha256sum").arg("--").arg(installer))?;
    // sha256sum marks a file name it had to escape with a leading backslash.
    let actual = printed
        .trim_start_matches('\\')
        .split_whitespace()
        .next()
        .unwrap_or_default();
    if actual != expected {
        return Err(format!(
            "{INSTALLER} has SHA-256 {actual}, {CHECKSUMS} says {expected}"
        ));
    }
    if checked_by(deadline, Command::new("gh").args(["auth", "status"])).is_err() {
        eprintln!("torlek upgrade: provenance not checked: gh is not installed or not logged in");
        return Ok(());
    }
    checked_by(
        deadline,
        Command::new("gh")
            .args(["attestation", "verify"])
            .arg(installer)
            .args(["--repo", REPOSITORY, "--signer-workflow"])
            .arg(format!("{REPOSITORY}/.github/workflows/release.yml"))
            .arg("--source-ref")
            .arg(format!("refs/tags/v{}", plan.to))
            .arg("--deny-self-hosted-runners"),
    )
    .map(drop)
}

/// The one digest `sums` lists for `name`.
fn listed_checksum<'sums>(sums: &'sums str, name: &str) -> Result<&'sums str, String> {
    let digests: Vec<&str> = sums
        .lines()
        .filter_map(|line| line.split_once("  "))
        .filter(|(_, file)| *file == name)
        .map(|(digest, _)| digest)
        .collect();
    match digests[..] {
        [digest] if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) => {
            Ok(digest)
        }
        _ => Err(format!(
            "{CHECKSUMS} does not list {name} once with a digest"
        )),
    }
}

fn switch_over(plan: &Plan, journal: &mut Journal<'_>) -> Result<(), String> {
    journal.enter(Step::Stop);
    systemctl("stop", &plan.unit)?;
    journal.enter(Step::BackUp);
    // By the old release's own daemon program: the database is still its schema.
    database(plan, "backup")?;
    journal.enter(Step::Switch);
    point_link(plan, &plan.new_bundle.join("bin/torlek"))?;
    journal.enter(Step::Install);
    install_daemon(plan, &plan.new_bundle)?;
    journal.enter(Step::Answer);
    wait_for_daemon(plan, &plan.to)
}

/// The old release, its database and its daemon, whatever `failed_at` had done of the switch.
/// A step that fails ends it: above all, the old daemon never starts after a failed restore.
fn roll_back(plan: &Plan, failed_at: Step) -> Result<(), String> {
    systemctl("stop", &plan.unit)?;
    // A new daemon that kept exiting used up the unit's start limit; the old one needs a start.
    // Refused for a unit systemd has unloaded, whose limit is gone too.
    if let Err(problem) = systemctl("reset-failed", &plan.unit) {
        eprintln!("torlek upgrade: {problem}");
    }
    if may_have_migrated(failed_at) {
        database(plan, "restore")?;
    }
    point_link(plan, &plan.old_link_target)?;
    install_daemon(plan, &plan.old_bundle)?;
    wait_for_daemon(plan, &plan.from)
}

/// Whether the new daemon may have opened the database by the time `step` ended.
fn may_have_migrated(step: Step) -> bool {
    matches!(step, Step::Install | Step::Answer)
}

/// What the owner runs to undo an upgrade that died at `step`; the same as [`roll_back`].
fn recovery_commands(plan: &Plan, step: Step) -> Vec<String> {
    if matches!(step, Step::Download | Step::Check | Step::Unpack) {
        return Vec::new();
    }
    let name = plan.profile.name();
    let old_program = |program: &str| shell_word(&plan.old_bundle.join("bin").join(program));
    let mut commands = vec![format!("systemctl --user stop {}", plan.unit)];
    if may_have_migrated(step) {
        commands.push(format!(
            "{} restore {} --profile {name}",
            old_program("torlek-daemon"),
            shell_word(&plan.backup)
        ));
    }
    commands.push(format!(
        "ln -sfn {} {}",
        shell_word(&plan.old_link_target),
        shell_word(&plan.link)
    ));
    commands.push(format!(
        "{} --profile {name} daemon install",
        old_program("torlek")
    ));
    commands
}

/// `path` as one word of a POSIX shell.
fn shell_word(path: &Path) -> String {
    let text = path.to_string_lossy();
    let is_plain = text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"/._-+@:".contains(&byte));
    if is_plain {
        text.into_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn systemctl(verb: &str, unit: &str) -> Result<(), String> {
    checked(Command::new("systemctl").args(["--user", verb, unit])).map(drop)
}

fn database(plan: &Plan, verb: &str) -> Result<(), String> {
    checked(
        Command::new(plan.old_bundle.join("bin/torlek-daemon"))
            .arg(verb)
            .arg(&plan.backup)
            .args(["--profile", plan.profile.name()]),
    )
    .map(drop)
}

/// Replaces the link in one rename, so `torlek` is always one of the two releases.
fn point_link(plan: &Plan, target: &Path) -> Result<(), String> {
    let named = |error: std::io::Error| format!("{}: {error}", plan.link.display());
    let staged = plan.link.with_file_name(".torlek.upgrade");
    match fs::remove_file(&staged) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(named(error)),
        _ => {}
    }
    std::os::unix::fs::symlink(target, &staged).map_err(named)?;
    fs::rename(&staged, &plan.link).map_err(named)
}

fn install_daemon(plan: &Plan, bundle: &Path) -> Result<(), String> {
    checked(Command::new(bundle.join("bin/torlek")).args([
        "--profile",
        plan.profile.name(),
        "daemon",
        "install",
    ]))
    .map(drop)
}

/// What asking a started daemon for its release came to.
enum Asked {
    Report(Box<VersionReportView>),
    /// Not listening yet, or not answering as a daemon does.
    NotYet(String),
    /// Its unit gave up: it will not answer.
    GaveUp,
}

fn daemon_socket() -> Result<PathBuf, String> {
    crate::agent::locate_socket_dir()
        .map(|directory| directory.join(cockpit_config::DAEMON_SOCKET))
        .map_err(|error| error.to_string())
}

fn wait_for_daemon(plan: &Plan, release: &str) -> Result<(), String> {
    let socket = daemon_socket()?;
    wait_for_release(release, plan.answer_within, ANSWER_PAUSE, || {
        match crate::agent::exchange_within(&socket, Request::VersionReport, REPORT_DEADLINE) {
            Ok(Reply::VersionReport { report }) => Asked::Report(report),
            Ok(other) => Asked::NotYet(format!("it answered {other:?}")),
            Err(_) if systemctl("is-failed", &plan.unit).is_ok() => Asked::GaveUp,
            Err(error) => Asked::NotYet(error.to_string()),
        }
    })
}

/// Asks until a daemon of `release` answers with a schema it knows.
fn wait_for_release(
    release: &str,
    deadline: Duration,
    pause: Duration,
    mut ask: impl FnMut() -> Asked,
) -> Result<(), String> {
    let asked_since = Instant::now();
    loop {
        match ask() {
            Asked::Report(report) if report.release != release => {
                return Err(format!(
                    "the daemon that answers runs {}, not {release}",
                    report.release
                ));
            }
            Asked::Report(report) => {
                return if crate::version::is_schema_compatible(&report) {
                    Ok(())
                } else {
                    Err(format!(
                        "the {release} daemon reports a database schema it does not know"
                    ))
                };
            }
            Asked::GaveUp => {
                return Err(format!(
                    "the {release} daemon does not stay up: `torlek logs` or `journalctl --user` \
                     says why"
                ));
            }
            Asked::NotYet(problem) if asked_since.elapsed() >= deadline => {
                return Err(format!(
                    "the {release} daemon did not answer within {} seconds: {problem}",
                    deadline.as_secs()
                ));
            }
            Asked::NotYet(_) => std::thread::sleep(pause),
        }
    }
}

/// Keeps this upgrade's backup and removes earlier ones and what an interrupted backup left,
/// once a daemon answers. An upgrade that never got to its backup keeps the earlier one.
fn forget_older_backups(plan: &Plan) {
    if !plan.backup.exists() {
        return;
    }
    let entries = match fs::read_dir(&plan.work_dir) {
        Ok(entries) => entries,
        Err(error) => {
            eprintln!("torlek upgrade: {}: {error}", plan.work_dir.display());
            return;
        }
    };
    for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
        let is_older_backup = path != plan.backup
            && path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with(BACKUP_PREFIX));
        if !is_older_backup {
            continue;
        }
        let removed = if path.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if let Err(error) = removed {
            eprintln!("torlek upgrade: {}: {error}", path.display());
        }
    }
}

/// Runs `command` to its end and returns what it printed; its failure carries its last words.
fn checked(command: &mut Command) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    finished(&program, command).map_err(|(_, problem)| problem)
}

/// [`checked`], with `command` and every program it started killed at `deadline`.
fn checked_by(deadline: Instant, command: &Command) -> Result<String, String> {
    const TIMED_OUT: i32 = 124;
    // `timeout 0` would not limit it at all.
    let seconds = deadline
        .saturating_duration_since(Instant::now())
        .as_secs()
        .max(1);
    let mut limited = Command::new("timeout");
    limited
        .args(["-k", "10", &seconds.to_string()])
        .arg(command.get_program())
        .args(command.get_args());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => limited.env(name, value),
            None => limited.env_remove(name),
        };
    }
    let program = command.get_program().to_string_lossy();
    finished(&program, &mut limited).map_err(|(code, problem)| {
        if code == Some(TIMED_OUT) {
            format!(
                "{program} did not finish: the steps before the daemon's stop may take {} \
                 minutes together",
                BEFORE_STOP_DEADLINE.as_secs() / 60
            )
        } else {
            problem
        }
    })
}

/// Its failure is the exit code and what the owner is told.
fn finished(program: &str, command: &mut Command) -> Result<String, (Option<i32>, String)> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| (None, format!("cannot run {program}: {error}")))?;
    let said = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err((
            output.status.code(),
            format!(
                "{program} failed ({}): {}",
                output.status,
                last_words(&said)
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The last lines of what a program said, which hold why it failed.
fn last_words(said: &str) -> String {
    const KEPT_LINES: usize = 3;
    let lines: Vec<&str> = said
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return "it said nothing".to_owned();
    }
    lines[lines.len().saturating_sub(KEPT_LINES)..].join(" / ")
}

#[cfg(test)]
mod tests;
