//! `torlek upgrade` (#1497) driven as a process in a temporary home: the real `install.sh`,
//! `tar` and `sha256sum` on a stand-in release, with stand-ins for `curl`, `systemd-run`,
//! `systemctl`, `gh` and both bundles' daemons. Nothing reaches the network, systemd or an
//! installation outside the home.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use cockpit_protocol::{
    HandshakeReply, Outcome, ProtocolVersion, Reply, Request, Response, SchemaOwnerView,
    ServerFrame, VersionReportView, Welcome,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const OLD: &str = "0.1.0-alpha.3";
const NEW: &str = "0.1.0-alpha.4";
const UNIT: &str = "torlek-dev.service";

struct Home {
    dir: TempDir,
}

impl Home {
    /// `OLD` installed by the README's archive route with its daemon running, and `NEW`
    /// published and on offer.
    fn new() -> Self {
        let home = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        for directory in ["stand-ins", "release", ".local/bin", "state/torlek-dev"] {
            fs::create_dir_all(home.path(directory)).unwrap();
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(home.path("run/torlek-dev"))
            .unwrap();
        home.unpack_old();
        home.write_programs();
        home.publish("answers");
        fs::write(home.path("state/torlek-dev/state.db"), "data of alpha.3").unwrap();
        fs::write(
            home.path("state/torlek-dev/update.json"),
            json!({"latest": {"version": NEW, "notes": "n"}, "last_attempt_at": i64::MAX / 2})
                .to_string(),
        )
        .unwrap();
        home.answer_as_the_running_daemon();
        let installed = home.torlek(&["daemon", "install"]);
        assert!(installed.status.success(), "{}", stderr(&installed));
        fs::remove_file(home.path("events")).unwrap();
        home
    }

    fn path(&self, below: &str) -> PathBuf {
        self.dir.path().join(below)
    }

    fn bundle(&self, version: &str) -> PathBuf {
        self.path(&format!(".local/lib/torlek/{}", bundle_name(version)))
    }

    fn unpack_old(&self) {
        let bundle = self.bundle(OLD);
        fs::create_dir_all(bundle.join("bin")).unwrap();
        fs::create_dir_all(bundle.join("share/torlek")).unwrap();
        fs::copy(env!("CARGO_BIN_EXE_torlek"), bundle.join("bin/torlek")).unwrap();
        let platform = format!("linux-{}", std::env::consts::ARCH);
        fs::write(
            bundle.join("share/torlek/manifest.json"),
            json!({"name": "torlek", "version": OLD, "platform": platform}).to_string(),
        )
        .unwrap();
        // `backup FILE` and `restore FILE`; the copy stands for the database's.
        self.script(
            &bundle.join("bin/torlek-daemon"),
            &format!(
                "echo \"old daemon program: $1\" >>'{home}/events'\n\
                 database='{home}/state/torlek-dev/state.db'\n\
                 case $1 in\n\
                 backup) cp \"$database\" \"$2\" ;;\n\
                 restore) cp \"$2\" \"$database\" ;;\n\
                 *) exit 2 ;;\n\
                 esac",
                home = self.dir.path().display()
            ),
        );
        symlink(bundle.join("bin/torlek"), self.path(".local/bin/torlek")).unwrap();
    }

    fn write_programs(&self) {
        let home = self.dir.path().display();
        // Answers GitHub's URLs from the `release` directory.
        self.stand_in(
            "curl",
            &format!(
                "output= url=\n\
                 while [ $# -gt 0 ]; do\n\
                 case $1 in --output) output=$2; shift ;; https://*) url=$1 ;; esac\n\
                 shift\n\
                 done\n\
                 echo \"$url\" >>'{home}/downloads'\n\
                 cp \"{home}/release/${{url##*/}}\" \"$output\""
            ),
        );
        self.stand_in("gh", "exit 1");
        // Runs the unit to its end, in the environment a user manager gives it.
        self.stand_in(
            "systemd-run",
            &format!(
                "echo \"$*\" >>'{home}/units'\n\
                 set -- \"$@\" --end\n\
                 while [ \"$1\" != -- ]; do\n\
                 case $1 in\n\
                 --setenv=*=*) set -- \"$@\" \"${{1#--setenv=}}\" ;;\n\
                 --setenv=*) set -- \"$@\" \"${{1#--setenv=}}=$(printenv \"${{1#--setenv=}}\")\" ;;\n\
                 esac\n\
                 shift\n\
                 done\n\
                 shift\n\
                 words=0\n\
                 for word in \"$@\"; do [ \"$word\" = --end ] && break; words=$((words + 1)); done\n\
                 count=0\n\
                 while [ $count -lt $words ]; do set -- \"$@\" \"$1\"; shift; count=$((count + 1)); done\n\
                 shift\n\
                 env -i HOME='{home}' XDG_RUNTIME_DIR='{home}/run' \"$@\" >'{home}/unit.log' 2>&1\n\
                 exit 0"
            ),
        );
        // The daemon that a `restart` starts is the one its unit names.
        self.stand_in(
            "systemctl",
            &format!(
                "echo \"systemctl $*\" >>'{home}/events'\n\
                 case \"$2 $3\" in\n\
                 'stop {UNIT}') : >'{home}/running' ;;\n\
                 'restart {UNIT}')\n\
                 if grep -q '{old}' '{home}/.config/systemd/user/{UNIT}'; then\n\
                 echo answers {OLD} >'{home}/running'\n\
                 else\n\
                 echo \"$(cat '{home}/new-daemon') {NEW}\" >'{home}/running'\n\
                 echo 'data of alpha.4' >'{home}/state/torlek-dev/state.db'\n\
                 fi ;;\n\
                 'is-failed {UNIT}') grep -q '^gives-up' '{home}/running' ;;\n\
                 esac",
                old = bundle_name(OLD),
            ),
        );
    }

    /// Publishes `NEW`, whose daemon `answers`, `gives-up` (its unit fails), is `silent` or is
    /// `incompatible` (it reports a newer schema than it knows).
    fn publish(&self, new_daemon: &str) {
        fs::write(self.path("new-daemon"), new_daemon).unwrap();
        let bundle = self.path("build").join(bundle_name(NEW));
        fs::create_dir_all(bundle.join("bin")).unwrap();
        let home = self.dir.path().display();
        self.script(
            &bundle.join("bin/torlek"),
            &format!(
                "case \"$*\" in\n\
                 version) echo 'torlek {NEW} (0123abcd)' ;;\n\
                 '--profile dev daemon install')\n\
                 echo 'new torlek: daemon install' >>'{home}/events'\n\
                 sed -i 's/{old}/{new}/' '{home}/.config/systemd/user/{UNIT}'\n\
                 systemctl --user restart {UNIT} ;;\n\
                 *) exit 2 ;;\n\
                 esac",
                old = bundle_name(OLD),
                new = bundle_name(NEW),
            ),
        );
        let archive = format!("{}.tar.gz", bundle_name(NEW));
        let packed = Command::new("tar")
            .arg("-czf")
            .arg(self.path("release").join(&archive))
            .arg("-C")
            .arg(self.path("build"))
            .arg(bundle_name(NEW))
            .status()
            .unwrap();
        assert!(packed.success());
        fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../install.sh"),
            self.path("release/install.sh"),
        )
        .unwrap();
        fs::write(
            self.path(&format!("release/v{NEW}")),
            json!({"tag_name": format!("v{NEW}"), "draft": false}).to_string(),
        )
        .unwrap();
        let sums = Command::new("sha256sum")
            .args(["install.sh", &archive])
            .current_dir(self.path("release"))
            .output()
            .unwrap();
        assert!(sums.status.success());
        fs::write(self.path("release/SHA256SUMS"), sums.stdout).unwrap();
    }

    fn stand_in(&self, program: &str, body: &str) {
        self.script(&self.path("stand-ins").join(program), body);
    }

    fn script(&self, path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Answers `version-report` as the daemon `running` names, and hangs up when it names none.
    fn answer_as_the_running_daemon(&self) {
        let listener = UnixListener::bind(self.path("run/torlek-dev/daemon.sock")).unwrap();
        let running = self.path("running");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let text = fs::read_to_string(&running).unwrap_or_default();
                if let Some((behaviour, release)) = text.trim().split_once(' ')
                    && !["gives-up", "silent"].contains(&behaviour)
                {
                    answer(stream.unwrap(), release, behaviour == "incompatible");
                }
            }
        });
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(self.path(".local/bin/torlek"));
        command
            .args(arguments)
            .env_clear()
            .env("HOME", self.dir.path())
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("stand-ins").display()),
            );
        command
    }

    fn torlek(&self, arguments: &[&str]) -> Output {
        self.command(arguments).output().unwrap()
    }

    /// Runs `torlek upgrade NEW`, which must start the unit, and returns `upgrade.json`.
    fn upgrade(&self) -> Value {
        let started = self.torlek(&["upgrade", NEW]);
        assert!(started.status.success(), "{}", stderr(&started));
        let text = fs::read_to_string(self.path("state/torlek-dev/upgrade.json"))
            .unwrap_or_else(|error| panic!("{error}: {}", self.text("unit.log")));
        serde_json::from_str(&text).unwrap()
    }

    /// The `upgrade.json` of an upgrade to `version` whose process died at `stop`.
    fn leave_cut_short(&self, version: &str, recovery: &Value) {
        fs::write(
            self.path("state/torlek-dev/upgrade.json"),
            json!({
                "from": OLD, "to": version, "state": "running", "step": "stop",
                "doing": "stopping the daemon", "problem": null, "recovery": recovery,
            })
            .to_string(),
        )
        .unwrap();
    }

    /// The lock as the upgrade of `unit` holds it, until the file is dropped.
    fn hold_the_lock_as(&self, unit: &str) -> fs::File {
        let path = self.path(".local/lib/torlek/.upgrade.lock");
        fs::write(&path, unit).unwrap();
        let file = fs::File::open(&path).unwrap();
        file.lock().unwrap();
        file
    }

    fn text(&self, below: &str) -> String {
        fs::read_to_string(self.path(below)).unwrap_or_default()
    }

    fn linked_bundle(&self) -> PathBuf {
        let program = fs::read_link(self.path(".local/bin/torlek")).unwrap();
        program.ancestors().nth(2).unwrap().to_path_buf()
    }

    fn backups(&self) -> Vec<String> {
        fs::read_dir(self.path("state/torlek-dev/upgrade"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("before-"))
            .collect()
    }

    fn assert_old_release_runs(&self) {
        assert_eq!(self.linked_bundle(), self.bundle(OLD));
        assert_eq!(self.text("running").trim(), format!("answers {OLD}"));
        assert_eq!(self.text("state/torlek-dev/state.db"), "data of alpha.3");
    }

    /// The upgrade failed at `step` before the daemon was touched, and `OLD` runs on.
    fn assert_failed_before_the_daemon_stopped(&self, progress: &Value, step: &str) {
        assert_eq!(progress["state"], "failed", "{progress}");
        assert_eq!(progress["step"], step, "{progress}");
        assert_eq!(progress["recovery"], json!([]), "{progress}");
        assert_eq!(self.text("events"), "");
        self.assert_old_release_runs();
    }
}

fn bundle_name(version: &str) -> String {
    format!("torlek-v{version}-linux-{}", std::env::consts::ARCH)
}

fn answer(stream: UnixStream, release: &str, is_incompatible: bool) {
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
    let send = |frame: Value| writeln!(&stream, "{frame}").unwrap();
    lines.next().expect("a hello").unwrap();
    let welcome = HandshakeReply::Accepted(Welcome {
        protocol_version: ProtocolVersion(1),
        capabilities: Vec::new(),
    });
    send(serde_json::to_value(welcome).unwrap());
    let request: Request = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    let report = VersionReportView {
        release: release.to_owned(),
        source_revision: None,
        instruction_manifest: "m".to_owned(),
        protocol_versions: vec![1],
        schema: vec![SchemaOwnerView {
            owner: "sessions".to_owned(),
            applied: if is_incompatible { 14 } else { 13 },
            known: 13,
        }],
        sessions: Vec::new(),
    };
    let response = ServerFrame::Response(Response {
        id: request.id,
        outcome: Outcome::Ok(Reply::VersionReport {
            report: Box::new(report),
        }),
    });
    send(serde_json::to_value(response).unwrap());
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn an_upgrade_switches_to_the_new_release_and_its_daemon() {
    let home = Home::new();

    let progress = home.upgrade();

    assert_eq!(progress["state"], "upgraded", "{progress}");
    assert_eq!(home.linked_bundle(), home.bundle(NEW));
    assert_eq!(home.text("running").trim(), format!("answers {NEW}"));
    let events = home.text("events");
    let order: Vec<&str> = events.lines().take(3).collect();
    assert_eq!(
        order,
        [
            format!("systemctl --user stop {UNIT}").as_str(),
            "old daemon program: backup",
            "new torlek: daemon install",
        ],
        "{events}"
    );
    let backups = home.backups();
    assert_eq!(backups.len(), 1, "{backups:?}");
    let backup = format!("state/torlek-dev/upgrade/{}", backups[0]);
    assert_eq!(home.text(&backup), "data of alpha.3");
}

#[test]
fn the_upgrade_runs_in_a_unit_of_its_own_with_the_daemons_environment() {
    let home = Home::new();

    let started = home
        .command(&["upgrade", NEW])
        .env(
            "PATH",
            format!(
                "/elsewhere:{}:/usr/bin:/bin",
                home.path("stand-ins").display()
            ),
        )
        .output()
        .unwrap();

    assert!(started.status.success(), "{}", stderr(&started));
    let unit = home.text("units");
    assert!(
        unit.contains("--user --collect --quiet --unit=upgrade-torlek-dev"),
        "{unit}"
    );
    assert!(
        unit.contains(&format!(
            "--setenv=PATH={}",
            home.path("stand-ins").display()
        )),
        "{unit}"
    );
    assert!(
        unit.contains(&format!("--profile dev upgrade --foreground {NEW}")),
        "{unit}"
    );
}

#[test]
fn an_installer_that_does_not_match_its_checksum_is_never_run() {
    let home = Home::new();
    fs::write(
        home.path("release/install.sh"),
        format!("touch '{}'", home.path("tampered").display()),
    )
    .unwrap();

    let progress = home.upgrade();

    home.assert_failed_before_the_daemon_stopped(&progress, "check");
    let problem = progress["problem"].as_str().unwrap();
    assert!(problem.contains("SHA-256"), "{problem}");
    assert!(!home.path("tampered").exists());
    assert!(!home.bundle(NEW).exists());
}

#[test]
fn an_installer_whose_provenance_gh_refuses_is_never_run() {
    let home = Home::new();
    home.stand_in(
        "gh",
        "[ \"$1\" = auth ] && exit 0\necho 'no attestation found' >&2\nexit 1",
    );

    let progress = home.upgrade();

    home.assert_failed_before_the_daemon_stopped(&progress, "check");
    let problem = progress["problem"].as_str().unwrap();
    assert!(problem.contains("no attestation found"), "{problem}");
    assert!(!home.bundle(NEW).exists());
}

#[test]
fn an_archive_that_does_not_unpack_leaves_the_old_release_running() {
    let home = Home::new();
    let archive = format!("{}.tar.gz", bundle_name(NEW));
    fs::write(home.path("release").join(archive), "not an archive").unwrap();

    let progress = home.upgrade();

    home.assert_failed_before_the_daemon_stopped(&progress, "unpack");
    let problem = progress["problem"].as_str().unwrap();
    assert!(problem.contains("integrity check failed"), "{problem}");
    assert!(!home.bundle(NEW).exists());
}

#[test]
fn a_failed_download_leaves_the_old_release_running() {
    let home = Home::new();
    fs::remove_file(home.path("release/SHA256SUMS")).unwrap();

    let progress = home.upgrade();

    home.assert_failed_before_the_daemon_stopped(&progress, "download");
}

/// A new daemon that behaves as `new_daemon` says is replaced by the old release, with the
/// database as it was; the owner is told `reason`.
fn assert_rolls_back(new_daemon: &str, reason: &str) {
    let home = Home::new();
    home.publish(new_daemon);

    let progress = home.upgrade();

    assert_eq!(progress["state"], "failed", "{progress}");
    assert_eq!(progress["step"], "answer", "{progress}");
    assert_eq!(progress["recovery"], json!([]), "{progress}");
    let problem = progress["problem"].as_str().unwrap();
    assert!(problem.contains(reason), "{problem}");
    home.assert_old_release_runs();
    assert!(
        home.text("events").contains("old daemon program: restore"),
        "{}",
        home.text("events")
    );
}

#[test]
fn a_new_daemon_that_does_not_stay_up_is_rolled_back() {
    assert_rolls_back("gives-up", "does not stay up");
}

#[test]
fn a_new_daemon_that_runs_without_answering_is_rolled_back_at_the_deadline() {
    let home = Home::new();
    home.publish("silent");

    let started = home
        .command(&["upgrade", NEW])
        .env("TORLEK_UPGRADE_WAIT_SECONDS", "2")
        .output()
        .unwrap();

    assert!(started.status.success(), "{}", stderr(&started));
    let progress = status(&home)["upgrade"].clone();
    assert_eq!(progress["state"], "failed", "{progress}");
    let problem = progress["problem"].as_str().unwrap();
    assert!(
        problem.contains("did not answer within 2 seconds"),
        "{problem}"
    );
    assert_eq!(progress["recovery"], json!([]), "{progress}");
    home.assert_old_release_runs();
}

#[test]
fn a_wait_that_is_not_a_number_of_seconds_starts_no_upgrade() {
    let home = Home::new();

    for wait in ["2m", "0", ""] {
        let refused = home
            .command(&["upgrade", NEW])
            .env("TORLEK_UPGRADE_WAIT_SECONDS", wait)
            .output()
            .unwrap();

        assert!(!refused.status.success(), "{wait:?}");
        assert!(
            stderr(&refused).contains("TORLEK_UPGRADE_WAIT_SECONDS"),
            "{wait:?}: {}",
            stderr(&refused)
        );
    }
    assert_eq!(home.text("units"), "");
}

/// The real `timeout`, with the deadline of the steps before the stop cut to a second.
#[test]
fn a_download_that_stalls_ends_the_upgrade_before_the_daemon_stops() {
    let home = Home::new();
    let curl = fs::read_to_string(home.path("stand-ins/curl")).unwrap();
    home.stand_in(
        "curl",
        &format!("case \"$*\" in *.tar.gz*) exec sleep 600 ;; esac\n{curl}"),
    );
    home.stand_in("timeout", "shift 3\nexec /usr/bin/timeout -k 1 1 \"$@\"");

    let progress = home.upgrade();

    let problem = progress["problem"].as_str().unwrap();
    assert!(problem.contains("did not finish"), "{problem}");
    home.assert_failed_before_the_daemon_stopped(&progress, "unpack");
}

#[test]
fn a_new_daemon_with_an_incompatible_schema_is_rolled_back() {
    assert_rolls_back("incompatible", "schema");
}

#[test]
fn a_rollback_that_fails_too_names_the_commands_that_recover() {
    let home = Home::new();
    home.publish("gives-up");
    let daemon = home.bundle(OLD).join("bin/torlek-daemon");
    let script = fs::read_to_string(&daemon)
        .unwrap()
        .replace("restore) cp \"$2\" \"$database\" ;;", "restore) exit 1 ;;");
    fs::write(&daemon, script).unwrap();

    let progress = home.upgrade();

    assert_eq!(progress["state"], "failed", "{progress}");
    let recovery: Vec<&str> = progress["recovery"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command.as_str().unwrap())
        .collect();
    let old = home.bundle(OLD);
    let backup = home
        .path("state/torlek-dev/upgrade")
        .join(&home.backups()[0]);
    assert_eq!(
        recovery,
        [
            format!("systemctl --user stop {UNIT}"),
            format!(
                "{}/bin/torlek-daemon restore {} --profile dev",
                old.display(),
                backup.display()
            ),
            format!(
                "ln -sfn {}/bin/torlek {}",
                old.display(),
                home.path(".local/bin/torlek").display()
            ),
            format!("{}/bin/torlek --profile dev daemon install", old.display()),
        ]
    );
    // Stopped, and not started again on a database whose restore failed.
    assert_eq!(home.text("running"), "");
    // The link was left on the new release, which is a stand-in here.
    let old_torlek = old.join("bin/torlek");
    fs::remove_file(home.path(".local/bin/torlek")).unwrap();
    symlink(old_torlek, home.path(".local/bin/torlek")).unwrap();
    let described = stdout(&home.torlek(&["upgrade"]));
    assert!(
        described.contains(&recovery.join(" &&\n    ")),
        "one failing stops the rest: {described}"
    );
}

#[test]
fn an_upgrade_tried_again_uses_the_unpacked_release_only_while_it_matches_its_archive() {
    let home = Home::new();
    home.publish("gives-up");
    assert_eq!(home.upgrade()["step"], "answer");

    assert_eq!(home.upgrade()["step"], "answer", "intact: unpacked again");
    home.script(&home.bundle(NEW).join("bin/torlek"), "echo planted");
    let progress = home.upgrade();

    assert_eq!(progress["step"], "unpack", "{progress}");
    assert!(
        progress["problem"]
            .as_str()
            .unwrap()
            .contains("differs from the release's archive"),
        "{progress}"
    );
    home.assert_old_release_runs();
}

#[test]
fn an_agent_session_cannot_start_an_upgrade() {
    let home = Home::new();

    for arguments in [&["upgrade", NEW][..], &["upgrade", "--foreground", NEW]] {
        let refused = home
            .command(arguments)
            .env("TORLEK_SESSION", "s-1")
            .output()
            .unwrap();

        assert!(!refused.status.success());
        assert!(
            stderr(&refused).contains("the owner's alone"),
            "{}",
            stderr(&refused)
        );
    }
    assert_eq!(home.text("units") + &home.text("downloads"), "");
    home.assert_old_release_runs();
}

#[test]
fn a_release_that_is_not_on_offer_is_refused() {
    let home = Home::new();

    let refused = home.torlek(&["upgrade", "0.1.0-alpha.9"]);

    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains(&format!("torlek upgrade {NEW}")),
        "{}",
        stderr(&refused)
    );
    assert_eq!(home.text("units"), "");
}

#[test]
fn an_installation_outside_the_archive_route_is_told_to_update_its_own_way() {
    let home = Home::new();
    let elsewhere = home.path("opt/torlek");
    fs::create_dir_all(elsewhere.parent().unwrap()).unwrap();
    fs::rename(home.bundle(OLD), &elsewhere).unwrap();
    let link = home.path(".local/bin/torlek");
    fs::remove_file(&link).unwrap();
    symlink(elsewhere.join("bin/torlek"), &link).unwrap();

    let refused = home.torlek(&["upgrade", NEW]);

    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("update it the way you installed it"),
        "{}",
        stderr(&refused)
    );
    assert_eq!(home.text("units"), "");
}

#[test]
fn another_state_directory_than_the_daemons_is_refused() {
    let home = Home::new();
    let other = home.path("other-state");
    fs::create_dir_all(other.join("torlek-dev")).unwrap();
    fs::copy(
        home.path("state/torlek-dev/update.json"),
        other.join("torlek-dev/update.json"),
    )
    .unwrap();

    let refused = home
        .command(&["upgrade", NEW])
        .env("XDG_STATE_HOME", &other)
        .output()
        .unwrap();

    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("XDG_STATE_HOME"),
        "{}",
        stderr(&refused)
    );
    assert_eq!(home.text("units"), "");
}

#[test]
fn upgrade_alone_says_what_it_would_do_and_changes_nothing() {
    let home = Home::new();

    let described = home.torlek(&["upgrade"]);

    let printed = stdout(&described);
    assert!(
        printed.contains(&format!("replaces {OLD} with {NEW}")),
        "{printed}"
    );
    assert!(printed.contains("running sessions continue"), "{printed}");
    assert_eq!(home.text("units") + &home.text("events"), "");
}

fn status(home: &Home) -> Value {
    serde_json::from_str(&stdout(&home.torlek(&["update", "status"]))).unwrap()
}

#[test]
fn the_tui_reads_the_last_upgrade_from_update_status() {
    let home = Home::new();
    assert_eq!(status(&home)["upgrade"], Value::Null);
    fs::remove_file(home.path("release/SHA256SUMS")).unwrap();
    home.upgrade();

    let upgrade = status(&home)["upgrade"].clone();

    assert_eq!(upgrade["to"], NEW);
    assert_eq!(upgrade["state"], "failed");
    assert_eq!(upgrade["step"], "download");
}

#[test]
fn an_upgrade_that_died_is_interrupted_and_one_that_holds_the_lock_runs() {
    let home = Home::new();
    let recovery = json!(["systemctl --user stop torlek-dev.service"]);
    home.leave_cut_short(NEW, &recovery);
    fs::write(home.path("running"), "").unwrap();

    let died = status(&home)["upgrade"].clone();
    assert_eq!(died["state"], "interrupted");
    assert_eq!(died["recovery"], recovery);

    let _lock = home.hold_the_lock_as("upgrade-torlek-dev.service");
    assert_eq!(status(&home)["upgrade"]["state"], "running");
    let refused = home.torlek(&["upgrade", NEW]);
    assert!(
        stderr(&refused).contains("already running"),
        "{}",
        stderr(&refused)
    );
    for told in [stderr(&refused), stdout(&home.torlek(&["upgrade"]))] {
        assert!(
            told.contains("systemctl --user stop upgrade-torlek-dev.service"),
            "how to end one that hangs: {told}"
        );
    }
}

#[test]
fn a_unit_that_finds_another_upgrade_running_says_so_in_the_record() {
    let home = Home::new();
    let _lock = home.hold_the_lock_as("upgrade-torlek.service");

    let refused = home.torlek(&["upgrade", "--foreground", NEW]);

    assert!(!refused.status.success());
    let shown = status(&home)["upgrade"].clone();
    assert_eq!(shown["state"], "failed", "{shown}");
    assert_eq!(shown["step"], "start", "{shown}");
    let problem = shown["problem"].as_str().unwrap();
    assert!(problem.contains("upgrade-torlek.service"), "{problem}");
    home.assert_old_release_runs();
}

#[test]
fn a_unit_that_finds_another_upgrade_running_keeps_the_record_that_one_writes() {
    let home = Home::new();
    home.leave_cut_short(NEW, &json!([]));
    let written = home.text("state/torlek-dev/upgrade.json");
    let _lock = home.hold_the_lock_as("upgrade-torlek-dev.service");

    home.torlek(&["upgrade", "--foreground", NEW]);

    assert_eq!(home.text("state/torlek-dev/upgrade.json"), written);
}

/// As when `torlek update check` finds a newer release while the unit starts.
#[test]
fn a_unit_whose_release_is_no_longer_on_offer_says_so_in_the_record() {
    let home = Home::new();

    let refused = home.torlek(&["upgrade", "--foreground", "0.1.0-alpha.2"]);

    assert!(!refused.status.success());
    let shown = status(&home)["upgrade"].clone();
    assert_eq!(shown["state"], "failed", "{shown}");
    assert_eq!(shown["to"], "0.1.0-alpha.2", "{shown}");
    let problem = shown["problem"].as_str().unwrap();
    assert!(
        problem.contains("not the newer release on offer"),
        "{problem}"
    );
}

#[test]
fn update_names_the_upgrade_command_beside_the_commands_by_hand() {
    let home = Home::new();

    let printed = stdout(&home.torlek(&["update"]));

    assert!(
        printed.contains(&format!("torlek upgrade {NEW}")),
        "{printed}"
    );
    assert!(printed.contains("sha256sum --check"), "{printed}");
}

#[test]
fn an_upgrade_cut_short_is_settled_for_good_once_the_installed_daemon_answers() {
    let home = Home::new();
    home.leave_cut_short(NEW, &json!(["a restore that would drop newer work"]));

    let settled = status(&home)["upgrade"].clone();
    assert_eq!(settled["state"], "failed", "{settled}");
    assert_eq!(settled["recovery"], json!([]), "{settled}");

    fs::write(home.path("running"), "").unwrap();
    assert_eq!(status(&home)["upgrade"]["recovery"], json!([]));
}

#[test]
fn an_unresolved_upgrade_is_shown_whatever_is_on_offer_and_blocks_another() {
    let home = Home::new();
    let recovery = json!(["systemctl --user stop torlek-dev.service"]);
    home.leave_cut_short("0.1.0-alpha.2", &recovery);
    fs::write(home.path("running"), "").unwrap();

    assert_eq!(status(&home)["upgrade"]["recovery"], recovery);
    let refused = home.torlek(&["upgrade", NEW]);

    assert!(!refused.status.success());
    assert!(
        stderr(&refused).contains("run them first"),
        "{}",
        stderr(&refused)
    );
    assert_eq!(home.text("units"), "");
    assert_eq!(status(&home)["upgrade"]["recovery"], recovery);

    let refused = home.torlek(&["upgrade", "--foreground", NEW]);

    assert!(!refused.status.success());
    assert_eq!(home.text("events"), "");
    assert_eq!(status(&home)["upgrade"]["recovery"], recovery);
}

#[test]
fn an_upgrade_that_cannot_back_up_keeps_the_earlier_backup() {
    let home = Home::new();
    fs::create_dir_all(home.path("state/torlek-dev/upgrade")).unwrap();
    fs::write(
        home.path("state/torlek-dev/upgrade/before-earlier.db"),
        "earlier",
    )
    .unwrap();
    let daemon = home.bundle(OLD).join("bin/torlek-daemon");
    home.script(&daemon, "echo 'no space left on device' >&2; exit 1");

    let progress = home.upgrade();

    assert_eq!(progress["step"], "back-up", "{progress}");
    assert_eq!(progress["recovery"], json!([]), "{progress}");
    home.assert_old_release_runs();
    assert_eq!(home.backups(), ["before-earlier.db"]);
}

#[test]
fn an_upgrade_removes_earlier_backups_and_what_an_interrupted_one_left() {
    let home = Home::new();
    let partial = home.path("state/torlek-dev/upgrade/before-earlier.db.partial-1");
    fs::create_dir_all(&partial).unwrap();
    fs::write(partial.join("copy.db"), "half").unwrap();
    fs::write(
        home.path("state/torlek-dev/upgrade/before-earlier.db"),
        "earlier",
    )
    .unwrap();

    home.upgrade();

    let backups = home.backups();
    assert_eq!(backups.len(), 1, "{backups:?}");
    assert!(
        backups[0].starts_with(&format!("before-{NEW}-")),
        "{backups:?}"
    );
}

#[test]
fn the_downloads_get_the_owners_proxy_without_showing_it_in_the_process_list() {
    let home = Home::new();
    let proxy = "http://user:secret@proxy.example:3128";
    let curl = fs::read_to_string(home.path("stand-ins/curl")).unwrap();
    let logged = format!(
        "echo \"$HTTPS_PROXY\" >>'{}'",
        home.path("proxies").display()
    );
    home.stand_in("curl", &format!("{logged}\n{curl}"));

    let started = home
        .command(&["upgrade", NEW])
        .env("HTTPS_PROXY", proxy)
        .output()
        .unwrap();

    assert!(started.status.success(), "{}", stderr(&started));
    assert_eq!(home.text("proxies").lines().next(), Some(proxy));
    assert!(
        !home.text("units").contains("secret"),
        "{}",
        home.text("units")
    );
}

/// `systemctl --user stop` on the upgrade's unit while it downloads leaves such a record.
#[test]
fn a_refusal_replaces_the_record_of_an_upgrade_ended_before_the_stop() {
    let home = Home::new();
    home.leave_cut_short(NEW, &json!([]));

    let refused = home.torlek(&["upgrade", "--foreground", "0.1.0-alpha.2"]);

    assert!(!refused.status.success());
    let shown = status(&home)["upgrade"].clone();
    assert_eq!(shown["state"], "failed", "{shown}");
    assert_eq!(shown["step"], "start", "{shown}");
    assert_eq!(shown["to"], "0.1.0-alpha.2", "{shown}");
}

#[test]
fn an_upgrade_its_unit_refuses_is_not_said_to_be_under_way() {
    let home = Home::new();
    home.leave_cut_short(NEW, &json!([]));
    let run_unit = fs::read_to_string(home.path("stand-ins/systemd-run")).unwrap();
    let state = home.path("state/torlek-dev/update.json");
    home.stand_in(
        "systemd-run",
        &format!(
            "sed -i 's/{NEW}/0.1.0-alpha.5/' '{}'\n{run_unit}",
            state.display()
        ),
    );

    let refused = home.torlek(&["upgrade", NEW]);

    assert!(!refused.status.success(), "{}", stdout(&refused));
    assert!(
        stderr(&refused).contains("on offer, which is 0.1.0-alpha.5"),
        "{}",
        stderr(&refused)
    );
    home.assert_old_release_runs();
}

/// Anything of the owner's can write both files, and the owner's terminal obeys escapes.
#[test]
fn what_an_upgrade_reads_back_from_its_files_is_printed_without_escapes() {
    let home = Home::new();
    let hostile = "refused \u{1b}]0;title\u{7}\u{1b}[2J\u{202e}desrever";
    let record = home.path("hostile.json");
    fs::write(
        &record,
        json!({
            "started_at_ms": 1, "from": OLD, "to": NEW, "state": "failed", "step": "start",
            "doing": "starting", "problem": hostile, "recovery": [],
        })
        .to_string(),
    )
    .unwrap();
    home.stand_in(
        "systemd-run",
        &format!(
            "cp '{}' '{}'",
            record.display(),
            home.path("state/torlek-dev/upgrade.json").display()
        ),
    );

    let from_record = stderr(&home.torlek(&["upgrade", NEW]));
    let _lock = home.hold_the_lock_as(hostile);
    let from_lock = stderr(&home.torlek(&["upgrade", NEW]));

    for printed in [from_record, from_lock] {
        assert!(printed.contains("desrever"), "{printed:?}");
        assert!(
            !printed.contains(['\u{1b}', '\u{7}', '\u{202e}']),
            "{printed:?}"
        );
    }
}

#[test]
fn update_status_says_an_upgrade_can_start_only_where_it_would() {
    let home = Home::new();
    assert_eq!(status(&home)["can_upgrade"], true);

    fs::write(home.path("running"), "").unwrap();
    home.leave_cut_short(NEW, &json!(["systemctl --user stop torlek-dev.service"]));
    assert_eq!(status(&home)["can_upgrade"], false, "unresolved");

    fs::remove_file(home.path("state/torlek-dev/upgrade.json")).unwrap();
    fs::remove_file(home.path(".config/systemd/user").join(UNIT)).unwrap();
    assert_eq!(status(&home)["can_upgrade"], false, "no daemon service");
}
