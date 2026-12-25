//! The versions in play (#1497): the installed release, which the installed `torlek` answers
//! for (`torlek update status`), the release this TUI runs, the one the daemon runs and each
//! live session's bundle (`version-report`), and the newer release that may be shown. One row
//! at the bottom of every screen, and a details view (`V`), which also starts an upgrade to the
//! newer release (`U`) and follows it: the installed `torlek upgrade` does the work, and
//! `torlek update status` says how far it is.

use cockpit_protocol::{SessionBundleView, VersionReportView};
use serde_json::Value;

/// What `torlek update status` answered. Read field by field: the installed `torlek` may be a
/// newer release that says more.
#[derive(Debug)]
pub(crate) struct InstalledRelease {
    pub(crate) version: String,
    offer: Option<NewerRelease>,
    /// How this installation is updated, when `torlek update` has no commands for it.
    route: Option<String>,
    /// Why the check or its state could not be read.
    problem: Option<String>,
    /// Whether its `torlek upgrade` would start here; releases without that verb do not say.
    can_upgrade: bool,
    upgrade: Option<Upgrade>,
}

/// The last `torlek upgrade`, while it still concerns this installation.
#[derive(Debug)]
struct Upgrade {
    /// Tells one attempt from the next.
    started_at_ms: Option<i64>,
    from: String,
    to: String,
    state: UpgradeState,
    /// The step it is at, or ended at, by name and in words.
    step: Option<String>,
    doing: String,
    problem: Option<String>,
    /// Whether the previous release is not back yet, and the owner has commands to run.
    needs_recovery: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpgradeState {
    Running,
    Upgraded,
    Failed,
    /// It stopped without an end: a power cut, or its unit was killed.
    Interrupted,
}

impl Upgrade {
    /// `None` for no upgrade, and for a state a later release may add.
    fn from_value(value: &Value) -> Option<Upgrade> {
        let text_of = |name: &str| value[name].as_str().map(str::to_owned);
        let state = match value["state"].as_str()? {
            "running" => UpgradeState::Running,
            "upgraded" => UpgradeState::Upgraded,
            "failed" => UpgradeState::Failed,
            "interrupted" => UpgradeState::Interrupted,
            _ => return None,
        };
        Some(Upgrade {
            started_at_ms: value["started_at_ms"].as_i64(),
            from: text_of("from")?,
            to: text_of("to")?,
            state,
            step: text_of("step"),
            doing: text_of("doing")?,
            problem: text_of("problem"),
            needs_recovery: value["recovery"]
                .as_array()
                .is_some_and(|commands| !commands.is_empty()),
        })
    }

    fn lines(&self) -> Vec<String> {
        let mut lines = vec![match self.state {
            UpgradeState::Running => {
                format!("Upgrading {} to {}: {}", self.from, self.to, self.doing)
            }
            UpgradeState::Upgraded => format!("Upgraded {} to {}", self.from, self.to),
            UpgradeState::Failed => {
                format!("The upgrade to {} failed while {}", self.to, self.doing)
            }
            UpgradeState::Interrupted => {
                format!(
                    "The upgrade to {} was cut short while {}",
                    self.to, self.doing
                )
            }
        }];
        if let Some(problem) = &self.problem {
            lines.push(format!("  {problem}"));
        }
        if matches!(self.state, UpgradeState::Running | UpgradeState::Upgraded) {
            return lines;
        }
        if self.needs_recovery {
            // Not listed here: a command copied off the screen has the line breaks it was
            // wrapped with, and `torlek upgrade` also says what each costs.
            lines.push(format!(
                "  run `torlek upgrade` in a terminal: it prints the commands that bring {} back",
                self.from
            ));
        } else {
            lines.push(format!("  {} is still installed and running", self.from));
        }
        if matches!(self.step.as_deref(), Some("download" | "check" | "unpack")) {
            // This pane has the daemon's environment, not that of the owner's shell.
            lines.push(format!(
                "  behind a proxy, run `torlek upgrade {}` in the shell that sets it",
                self.to
            ));
        }
        lines
    }
}

/// Where the owner's `U` stands, until `torlek update status` tells of the upgrade itself.
#[derive(Debug, Default)]
enum UpgradeStart {
    #[default]
    NotAsked,
    /// `torlek upgrade` was asked for and has not answered.
    Asked,
    /// The upgrade began; a status read since then shows it.
    Started,
    Refused(String),
}

#[derive(Debug)]
struct NewerRelease {
    version: String,
    url: String,
    notes: String,
}

impl InstalledRelease {
    fn from_json(text: &str) -> Result<Self, String> {
        let answer: Value = serde_json::from_str(text)
            .map_err(|error| format!("`torlek update status` answered no JSON: {error}"))?;
        let text_of = |value: &Value| value.as_str().map(str::to_owned);
        let version = text_of(&answer["installed"])
            .ok_or("`torlek update status` named no installed release")?;
        let offer = &answer["offer"];
        let offer = match (
            text_of(&offer["version"]),
            text_of(&offer["url"]),
            text_of(&offer["notes"]),
        ) {
            (Some(version), Some(url), Some(notes)) => Some(NewerRelease {
                version,
                url,
                notes,
            }),
            _ => None,
        };
        Ok(Self {
            version,
            offer,
            route: text_of(&answer["route"]),
            problem: text_of(&answer["problem"]),
            can_upgrade: answer["can_upgrade"] == true,
            upgrade: Upgrade::from_value(&answer["upgrade"]),
        })
    }
}

/// What the running daemon says about itself.
#[derive(Debug)]
struct RunningDaemon {
    release: String,
    /// `None` from a daemon older than version reports, which names its release alone.
    report: Option<Box<VersionReportView>>,
}

#[derive(Debug, Default)]
pub(crate) struct Versions {
    /// This TUI's release; `None` in an app built without one, which shows no row.
    tui: Option<String>,
    /// `None` until the installed `torlek` answered.
    installed: Option<Result<InstalledRelease, String>>,
    /// `None` while the daemon answers no version request.
    daemon: Option<RunningDaemon>,
    upgrade_start: UpgradeStart,
    /// The attempt that was the last one when the owner asked for another.
    attempt_before: Option<i64>,
}

impl Versions {
    pub(crate) fn of_tui(release: &str) -> Versions {
        Versions {
            tui: Some(release.to_owned()),
            ..Versions::default()
        }
    }

    pub(crate) fn installed_answered(&mut self, answer: Result<String, String>) {
        self.installed = Some(answer.and_then(|text| InstalledRelease::from_json(&text)));
        self.forget_told_start();
    }

    /// Drops what `U` led to once the status tells more: of an attempt newer than the one known
    /// then, or of no release on offer. A status read before the upgrade began tells neither.
    fn forget_told_start(&mut self) {
        let is_over = matches!(
            self.upgrade_start,
            UpgradeStart::Started | UpgradeStart::Refused(_)
        );
        let Some(installed) = self.installed_release().filter(|_| is_over) else {
            return;
        };
        let is_newer_attempt = installed
            .upgrade
            .as_ref()
            .is_some_and(|upgrade| upgrade.started_at_ms != self.attempt_before);
        if is_newer_attempt || installed.offer.is_none() {
            self.upgrade_start = UpgradeStart::NotAsked;
        }
    }

    /// The release `U` upgrades to: the one on offer, when `torlek upgrade` can install it and
    /// none is under way.
    pub(crate) fn upgrade_target(&self) -> Option<&str> {
        let installed = self.installed_release()?;
        let offer = installed.offer.as_ref()?;
        (installed.can_upgrade && !self.is_upgrading()).then_some(offer.version.as_str())
    }

    pub(crate) fn upgrade_asked(&mut self) {
        self.attempt_before = self.upgrade().and_then(|upgrade| upgrade.started_at_ms);
        self.upgrade_start = UpgradeStart::Asked;
    }

    pub(crate) fn upgrade_started(&mut self, answer: Result<(), String>) {
        self.upgrade_start = match answer {
            Ok(()) => UpgradeStart::Started,
            Err(problem) => UpgradeStart::Refused(problem),
        };
        self.forget_told_start();
    }

    fn upgrade(&self) -> Option<&Upgrade> {
        self.installed_release()?.upgrade.as_ref()
    }

    fn is_upgrading(&self) -> bool {
        matches!(
            self.upgrade_start,
            UpgradeStart::Asked | UpgradeStart::Started
        ) || self
            .upgrade()
            .is_some_and(|upgrade| upgrade.state == UpgradeState::Running)
    }

    /// What the row says of an upgrade; `None` once it is done: the versions then say the rest.
    fn upgrade_part(&self) -> Option<String> {
        match &self.upgrade_start {
            UpgradeStart::Asked | UpgradeStart::Started => {
                return Some("starting the upgrade".to_owned());
            }
            UpgradeStart::Refused(_) => return Some("the upgrade did not start".to_owned()),
            UpgradeStart::NotAsked => {}
        }
        let upgrade = self.upgrade()?;
        // The old release runs and the owner put the new one off: nothing is left to say.
        let is_settled = !upgrade.needs_recovery
            && self
                .installed_release()
                .is_none_or(|installed| installed.offer.is_none());
        if is_settled && upgrade.state != UpgradeState::Running {
            return None;
        }
        match upgrade.state {
            UpgradeState::Running => {
                Some(format!("upgrading to {}: {}", upgrade.to, upgrade.doing))
            }
            UpgradeState::Upgraded => None,
            UpgradeState::Failed => Some(format!("the upgrade to {} failed", upgrade.to)),
            UpgradeState::Interrupted => {
                Some(format!("the upgrade to {} was cut short", upgrade.to))
            }
        }
    }

    /// What `U` asks the owner to confirm.
    pub(crate) fn upgrade_question(&self, target: &str) -> Vec<String> {
        let installed = self.installed_version().unwrap_or("unknown");
        vec![
            format!("Upgrade Torlek {installed} to {target}?"),
            "y to confirm, any other key cancels".to_owned(),
            String::new(),
            format!("Downloads and checks {target}, then restarts the daemon on it."),
            "Running sessions continue on their old bundle; restart each when it suits you."
                .to_owned(),
            "The state database is backed up first.".to_owned(),
            format!("If the new daemon does not answer, {installed} comes back."),
            "Alpha releases may reset your data: read the release notes first (V).".to_owned(),
        ]
    }

    pub(crate) fn daemon_reported(&mut self, report: Box<VersionReportView>) {
        self.daemon = Some(RunningDaemon {
            release: report.release.clone(),
            report: Some(report),
        });
    }

    pub(crate) fn daemon_named(&mut self, release: String) {
        self.daemon = Some(RunningDaemon {
            release,
            report: None,
        });
    }

    pub(crate) fn daemon_lost(&mut self) {
        self.daemon = None;
    }

    fn installed_release(&self) -> Option<&InstalledRelease> {
        self.installed.as_ref()?.as_ref().ok()
    }

    fn installed_version(&self) -> Option<&str> {
        self.installed_release()
            .map(|installed| installed.version.as_str())
    }

    /// Whether this TUI runs another release than the installed one.
    fn is_tui_outdated(&self) -> bool {
        self.installed_version()
            .zip(self.tui.as_deref())
            .is_some_and(|(installed, tui)| installed != tui)
    }

    /// Whether `R` reopens the TUI on the installed release. Not during an upgrade: that one
    /// goes away again if its daemon does not answer.
    pub(crate) fn can_reopen(&self) -> bool {
        self.is_tui_outdated() && !self.is_upgrading()
    }

    fn is_daemon_outdated(&self) -> bool {
        self.installed_version()
            .zip(self.daemon.as_ref())
            .is_some_and(|(installed, daemon)| installed != daemon.release)
    }

    /// The live sessions whose helpers and instructions are not the running daemon's, or not
    /// of the installed release.
    fn older_sessions(&self) -> Vec<&SessionBundleView> {
        let Some(report) = self
            .daemon
            .as_ref()
            .and_then(|daemon| daemon.report.as_deref())
        else {
            return Vec::new();
        };
        let installed = self.installed_version();
        report
            .sessions
            .iter()
            .filter(|session| {
                session.bundle.as_ref().is_none_or(|bundle| {
                    bundle.release != report.release
                        || bundle.instruction_manifest != report.instruction_manifest
                        || installed.is_some_and(|installed| bundle.release != installed)
                })
            })
            .collect()
    }

    /// The row every screen ends with; `None` in an app built without a release.
    pub(crate) fn row(&self) -> Option<String> {
        let tui = self.tui.as_deref()?;
        let upgrade = self.upgrade_part();
        // The versions differ until it ends, and the daemon goes away: only the step matters.
        if let Some(step) = upgrade.as_ref().filter(|_| self.is_upgrading()) {
            return Some(format!("{step} · V details"));
        }
        let mut parts = Vec::new();
        let offer = self
            .installed_release()
            .and_then(|installed| installed.offer.as_ref());
        match &self.installed {
            // Not answered yet: only this TUI's release is known.
            None => parts.push(format!("TUI {tui}")),
            // An older release installed again cannot say which it is; the daemon still can.
            Some(Err(_)) => {
                parts.push(format!("TUI {tui} · installed unknown"));
                if let Some(daemon) = self.daemon.as_ref().filter(|daemon| daemon.release != tui) {
                    parts.push(format!("daemon {}", daemon.release));
                }
            }
            Some(Ok(installed)) if self.is_tui_outdated() || self.is_daemon_outdated() => {
                let daemon = self
                    .daemon
                    .as_ref()
                    .map_or("not answering", |daemon| daemon.release.as_str());
                parts.push(format!(
                    "installed {} · TUI {tui} · daemon {daemon}",
                    installed.version
                ));
                if let Some(offer) = offer {
                    parts.push(format!("{} available", offer.version));
                }
            }
            Some(Ok(installed)) => parts.push(match offer {
                Some(offer) => {
                    format!(
                        "torlek {} -> {} available",
                        installed.version, offer.version
                    )
                }
                None => format!("torlek {}", installed.version),
            }),
        }
        let has_upgrade_news = upgrade.is_some();
        parts.extend(upgrade);
        let older_count = self.older_sessions().len();
        match older_count {
            0 => {}
            1 => parts.push("1 session on an older bundle".to_owned()),
            count => parts.push(format!("{count} sessions on an older bundle")),
        }
        let has_problem = match &self.installed {
            None => false,
            Some(Err(_)) => true,
            Some(Ok(installed)) => installed.problem.is_some(),
        };
        if has_upgrade_news {
            parts.push("V details".to_owned());
        } else if offer.is_some() {
            parts.push("V release notes".to_owned());
            if self.upgrade_target().is_some() {
                parts.push("U upgrade".to_owned());
            }
        } else if has_problem
            || older_count > 0
            || self.is_tui_outdated()
            || self.is_daemon_outdated()
        {
            parts.push("V details".to_owned());
        }
        Some(parts.join(" · "))
    }

    /// The details view, one string per line.
    pub(crate) fn details(&self) -> Vec<String> {
        let daemon = self
            .daemon
            .as_ref()
            .map_or("not answering", |daemon| daemon.release.as_str());
        let mut lines = vec![
            format!(
                "installed  {}",
                self.installed_version().unwrap_or("unknown")
            ),
            format!("TUI        {}", self.tui.as_deref().unwrap_or("unknown")),
            format!("daemon     {daemon}"),
        ];
        if let Some(Err(problem)) = &self.installed {
            lines.push(format!("the installed release is unknown: {problem}"));
        }
        match &self.upgrade_start {
            UpgradeStart::Asked | UpgradeStart::Started => {
                lines.push("Starting the upgrade".to_owned());
            }
            UpgradeStart::Refused(problem) => {
                lines.push("The upgrade did not start".to_owned());
                lines.push(format!("  {problem}"));
            }
            UpgradeStart::NotAsked => {
                lines.extend(self.upgrade().map(Upgrade::lines).unwrap_or_default());
            }
        }
        if let Some(installed) = self.installed_version() {
            if self.can_reopen() {
                lines.push(format!("TUI: press R to reopen it on {installed}"));
            }
            // An upgrade restarts it by itself.
            if self.is_daemon_outdated() && !self.is_upgrading() {
                lines.push(
                    "daemon: restart it with `torlek daemon install`; agent sessions keep running"
                        .to_owned(),
                );
            }
        }
        let older = self.older_sessions();
        if !older.is_empty() {
            lines.push(String::new());
            lines.push("Sessions on an older bundle".to_owned());
            for session in older {
                let release = session
                    .bundle
                    .as_ref()
                    .map_or("bundle not recorded", |bundle| bundle.release.as_str());
                lines.push(format!(
                    "  {} ({}): {release}",
                    session.session, session.state
                ));
            }
            lines.push(if self.is_daemon_outdated() {
                "  once the daemon is restarted, select one and press r to restart it".to_owned()
            } else {
                "  select one and press r to restart it".to_owned()
            });
        }
        if let Some(installed) = self.installed_release() {
            lines.extend(update_lines(installed, self.upgrade_target().is_some()));
        }
        lines
    }
}

/// The newer release and how this installation is updated.
fn update_lines(installed: &InstalledRelease, can_upgrade: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(problem) = &installed.problem {
        lines.push(String::new());
        lines.push(format!("update check: {problem}"));
    }
    let route = installed.route.as_deref();
    let Some(offer) = &installed.offer else {
        if let Some(route) = route {
            lines.push(String::new());
            lines.push(route.to_owned());
        }
        return lines;
    };
    lines.push(String::new());
    lines.push(format!("Newer release: {}", offer.version));
    lines.push(match route {
        Some(route) => route.to_owned(),
        None if can_upgrade => {
            "press U to upgrade; `torlek update` in a terminal prints the commands by hand"
                .to_owned()
        }
        None => "to update, run `torlek update` in a terminal: it prints the commands".to_owned(),
    });
    lines.push(
        "or `torlek update later` (3 days), `torlek update skip`, `torlek update checks off`"
            .to_owned(),
    );
    lines.push(offer.url.clone());
    lines.push(String::new());
    lines.extend(offer.notes.lines().map(str::to_owned));
    lines
}
