//! The versions in play (#1497): the installed release, which the installed `torlek` answers
//! for (`torlek update status`), the release this TUI runs, the one the daemon runs and each
//! live session's bundle (`version-report`), and the newer release that may be shown. One row
//! at the bottom of every screen, and a details view (`V`).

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

    /// Whether this TUI runs another release than the installed one, so reopening it helps.
    pub(crate) fn is_tui_outdated(&self) -> bool {
        self.installed_version()
            .zip(self.tui.as_deref())
            .is_some_and(|(installed, tui)| installed != tui)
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
        if offer.is_some() {
            parts.push("V release notes".to_owned());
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
        if let Some(installed) = self.installed_version() {
            if self.is_tui_outdated() {
                lines.push(format!("TUI: press R to reopen it on {installed}"));
            }
            if self.is_daemon_outdated() {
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
            lines.extend(update_lines(installed));
        }
        lines
    }
}

/// The newer release and how this installation is updated.
fn update_lines(installed: &InstalledRelease) -> Vec<String> {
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
    lines.push(
        route
            .unwrap_or("to update, run `torlek update` in a terminal: it prints the commands")
            .to_owned(),
    );
    lines.push(
        "or `torlek update later` (3 days), `torlek update skip`, `torlek update checks off`"
            .to_owned(),
    );
    lines.push(offer.url.clone());
    lines.push(String::new());
    lines.extend(offer.notes.lines().map(str::to_owned));
    lines
}
