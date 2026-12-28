//! `cockpit`: the command-line frontend. Verbs that must work without the daemon (report 09)
//! call their capability crate directly; that list is fixed in report 02 (#77). Every other
//! verb goes to the daemon through `cockpit-client`. `--profile NAME` before the verb selects
//! the profile (#196, [`profile`]).
#![deny(
    clippy::print_stdout,
    reason = "`print!` panics on a closed stdout (#275): write through `out!`/`outln!`"
)]

/// `print!` through [`write_stdout`]: exits instead of panicking when stdout is closed.
macro_rules! out {
    ($($argument:tt)*) => {
        $crate::write_stdout(format_args!($($argument)*))
    };
}

/// `println!` through [`write_stdout`]: exits instead of panicking when stdout is closed.
macro_rules! outln {
    ($($argument:tt)*) => {
        out!("{}\n", format_args!($($argument)*))
    };
}

mod account;
mod agent;
mod approvals;
mod ask;
mod bug_report;
mod check;
mod containers;
mod coordination;
mod credentials;
mod daemon;
mod daemon_install;
mod desktop_import_unit;
mod desktop_session;
mod doctor;
mod installations;
mod instructions;
mod logs;
mod mcp;
mod network;
mod notifier_unit;
mod notify;
mod old_sandbox;
mod onboarding;
mod profile;
mod projects;
mod push;
mod queue;
mod resources;
mod sessions;
mod setup;
mod skills;
mod status_page;
mod storage;
mod terminal;
mod todo;
mod tui;
mod update;
mod usage;
mod version;
mod workflow;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: torlek [--profile NAME] VERB ...
       torlek config show [--project DIR] [--set KEY=VALUE]...
       torlek config reload
       torlek logs level [DIRECTIVES [--for Ns|Nm] | --revert]
       torlek agent report [--state working|waiting] [--label TEXT] [--doing TEXT] [--needs-input QUESTION | --dialog QUESTION] [--prompt] [--outcome completed|failed|quota-stopped|network-lost] [--outcome-reason TEXT] [--conversation ID [--conversation-ends]]
       torlek agent report --compaction started|ended|failed [--compaction-trigger auto|manual] [--compaction-tokens-before N] [--compaction-tokens-after N] [--conversation ID]
       torlek agent reports
       torlek agent sessions [--watch]
       torlek agent message SESSION TEXT
       torlek agent inbox
       torlek agent escalate SESSION
       torlek agent start DIR [--agent NAME] [--prompt TEXT] [--clone BRANCH] [--model MODEL] [--effort LEVEL]
       torlek agent end SESSION
       torlek push [--force]
       torlek agent report-bug DESCRIPTION [--kind timeout|unreachable|internal|other] [--component NAME] [--steps TEXT] [--requested-by-owner]
       torlek bug-report new DESCRIPTION [--title TEXT] [--steps TEXT] [--since 2h|RFC3339]
       torlek bug-report list [--all] | show ID | discard ID
       torlek bug-report edit ID [--title TEXT] [--description TEXT] [--steps TEXT]
       torlek bug-report send ID [--gh | --print] [--anyway] | send ID --filed URL|NUMBER
       torlek project add DIR [--name NAME]
       torlek project list
       torlek project show PROJECT
       torlek project token set|show|clear PROJECT [--api]
       torlek project push-branch add|remove PROJECT PATTERN
       torlek project push-branch list PROJECT
       torlek project protect PROJECT --check NAME [--check NAME]...
       torlek project remove PROJECT
       torlek checkout list [PROJECT]
       torlek checkout clone PROJECT BRANCH
       torlek checkout review PROJECT PULL_REQUEST
       torlek checkout claim CHECKOUT HOLDER
       torlek checkout release CHECKOUT HOLDER
       torlek checkout sweep [--dry-run]
       torlek checkout push CHECKOUT [--branch BRANCH --commit COMMIT]
       torlek status serve [--port N] [--host TAILNET_NAME]
       torlek storage
       torlek storage outputs [prune]
       torlek storage database [prune]
       torlek storage prune CHECKOUT [--dry-run] | --plan ID --revision N --epoch E --confirm | status ID | abandon ID --revision N --epoch E
       torlek usage quota | cost [--days N] | digest [--days N]
       torlek ask run [--cwd DIR] [--write DIR]... [--host HOST]... [--no-wait] --reason TEXT COMMAND | --wait ID | --check
       torlek ask guide [--cwd DIR] < GUIDE | --wait ID
       torlek ask service NAME --reason TEXT
       torlek ask service containers --port PORT --reason TEXT
       torlek approval list [--all [--since 2h|RFC3339]] | show ID | decline ID | input ID [--shown] < LINE
       torlek approval stop ID | purge-output ID | sudo-password ID ASK < PASSWORD
       torlek approval approve ID --revision REVISION --digest DIGEST [--always]
       torlek approval always [revoke ID]
       torlek approval edit ID --revision REVISION COMMAND
       torlek guide show ID | answer ID STEP [ANSWER] | stuck ID STEP NOTE | close ID
       torlek account sign-in PROVIDER ACCOUNT | grant PROJECT PROVIDER ACCOUNT | grants [PROJECT] | revoke GRANT
       torlek network list [--all [--since 2h|RFC3339]] | allow ID [--always] | deny ID | grants [PROJECT] | revoke GRANT
       torlek network grant PROJECT github.com | docker-hub
       torlek network grant PROJECT HOST --push
       torlek containers record PROJECT
       torlek setup engine-masks|root-run [--uninstall]
       torlek session send ID MESSAGE | cancel ID
       torlek session new DIR [--agent NAME] [--prompt TEXT] [--clone BRANCH] [--model MODEL] [--effort LEVEL] [--compaction-threshold VALUE]
       torlek session review PROJECT PULL_REQUEST [--agent NAME] [--model MODEL] [--effort LEVEL] [--compaction-threshold VALUE]
       torlek session list [--ended]
       torlek session restart SESSION|--all
       torlek session sleep|wake|resume|end|show SESSION
       torlek session end --finished
       torlek session paste-image
       torlek session link SESSION URL
       torlek session budget SESSION MINUTES|none
       torlek session grant SESSION observe-sessions|message-sessions|start-sessions|end-sessions [--all-projects] [--per-hour N [--without-confirmation]] [--max-active N]
       torlek session revoke SESSION observe-sessions|message-sessions|start-sessions|end-sessions
       torlek session grants SESSION
       torlek session sandbox SESSION
       torlek session sandbox-record SESSION --client CLIENT --observed TEXT...
       torlek sandbox show DIR [--agent NAME]
       torlek provider list
       torlek provider credential set|show|clear PROVIDER [--variable NAME]
       torlek skills
       torlek desktop-session import
       torlek init
       torlek doctor [--project DIR | --remove-old-sandbox]
       torlek tui [--version]
       torlek notify [--version]
       torlek notify away on|off
       torlek version [--all]
       torlek update [status | check | later | skip | checks on|off]
       torlek upgrade [VERSION]
       torlek daemon install
       torlek todo add TITLE [--project P] [--notes TEXT] [--kind KIND] [--priority 1-6] [--after ID]...
       torlek todo propose TITLE --why TEXT [--project P] [--notes TEXT] [--kind KIND]
       torlek todo blocked TITLE --why TEXT [--notes TEXT]
       torlek todo list [--project P] [--all] | show ID | delete ID
       torlek todo issues PROJECT
       torlek todo start ID | done ID [--summary TEXT] | reopen ID
       torlek todo targets
       torlek todo handoff ID SESSION --revision R --state-revision R --launch N
       torlek todo edit ID [--revision R] [--title T] [--notes TEXT] [--kind KIND]
       torlek todo priority ID LEVEL | queue ID | unqueue ID | approve ID | decline ID
       torlek todo budget ID MINUTES|none | economy ID on|off
       torlek todo after ID ON... | unwait ID ON...
       torlek todo image add ID FILE | image get ID NUMBER FILE
       torlek todo draft save (ID | --new PROJECT) [--title T] [--notes TEXT] [--revision R]
       torlek todo drafts | draft discard (ID | --new PROJECT)
       torlek workflow presets | start ITEM [--preset NAME] | cancel ID
       torlek workflow list [--project P] [--all] | show ID | packet ID
       torlek workflow begin ID | checkpoint ID NOTE | unblock ID
       torlek workflow complete ID [--step N --attempt N] --changed T --checked T --outcome T [--needs-human T] [--evidence REF]... [--waive REQUIREMENT]...
       torlek workflow release ID [--changed T --checked T --outcome T [--needs-human T] [--evidence REF]...]
       torlek workflow block ID ACTION --detail TEXT
       torlek check run CHECK --project P [--checkout PATH] | gate [--project P] [--checkout PATH]
       torlek check pending --project P [--after N]
       torlek check resolve-pending RUN --project P --revision N --epoch E
       torlek check claim CHECK STATEMENT
       torlek resources status | profile normal|foreground | pause-queue | resume-queue
       torlek resources check WORKLOAD --cpu MILLICORES --memory MIB [--require CONTROL]...
       torlek resources checkpoint RESERVATION | stop RESERVATION
       torlek queue explain [ITEM] | dispatch
       torlek --skill
       torlek docs [TOPIC]
       torlek brief [--measure]
       torlek mcp";

fn main() -> ExitCode {
    let mut all_arguments = std::env::args_os();
    let command_name = all_arguments.next();
    // OsString: a project path need not be UTF-8.
    let mut arguments: Vec<OsString> = all_arguments.collect();
    let flag = match arguments.first().and_then(|word| word.to_str()) {
        Some("--profile") => match arguments.get(1).map(|name| name.to_str()) {
            Some(Some(name)) => Some(name.to_owned()),
            Some(None) => return usage_error(Some("--profile: not UTF-8".to_owned())),
            None => return usage_error(Some("--profile needs a name".to_owned())),
        },
        _ => None,
    };
    if flag.is_some() {
        arguments.drain(..2);
    }
    if let Err(problem) = profile::select(flag.as_deref(), command_name.as_deref()) {
        eprintln!("torlek: {problem}");
        return ExitCode::from(2);
    }
    let verb_name = arguments
        .first()
        .map(|word| word.to_string_lossy().into_owned())
        .unwrap_or_default();
    let verb: Vec<Option<&str>> = arguments.iter().take(2).map(|word| word.to_str()).collect();
    match verb[..] {
        [] => onboarding::first_run(),
        [Some("init"), ..] => onboarding::init(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("--skill"), ..] => instructions::skill(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("docs"), ..] => instructions::docs(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("brief"), ..] => instructions::brief(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("mcp"), ..] => mcp::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("config"), Some("show")] => config_show(&arguments[2..]),
        [Some("config"), Some("reload")] => config_reload(&arguments[2..]),
        [Some("agent"), Some("report")] => agent::report(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("reports")] => agent::reports(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("sessions")] => coordination::sessions(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("message")] => coordination::message(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("inbox")] => coordination::inbox(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("escalate")] => coordination::escalate(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("start")] => coordination::start(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("end")] => coordination::end(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("agent"), Some("report-bug")] => bug_report::agent_report(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("bug-report"), ..] => match bug_report::parse(&arguments[1..]) {
            Ok(verb) => bug_report::run(verb),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("push"), ..] => push::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("ask"), Some("run")] => ask::run(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("ask"), Some("guide")] => ask::guide(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("ask"), Some("service")] => ask::service(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some(verb @ ("approval" | "guide")), ..] => {
            match approvals::parse(verb, &arguments[1..]) {
                Ok(command) => approvals::run(command),
                Err(problem) => verb_usage_error(&verb_name, problem),
            }
        }
        [Some("account"), ..] => match account::parse(&arguments[1..]) {
            Ok(account::Verb::SignIn { provider, account }) => account::sign_in(provider, account),
            Ok(account::Verb::Grants(command)) => account::run_grants(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("network"), ..] => match network::parse(&arguments[1..]) {
            Ok(command) => network::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("containers"), ..] => match containers::parse(&arguments[1..]) {
            Ok(command) => containers::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("setup"), ..] => match setup::parse(&arguments[1..]) {
            Ok((helper, uninstall)) => setup::run(helper, uninstall),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("project"), Some("token")] => credentials::project_token(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("project"), Some("protect"), ..] => projects::protect(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("project"), Some("show"), ..] => projects::show(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some(verb @ ("project" | "checkout")), ..] => {
            match projects::parse(verb, &arguments[1..]) {
                Ok((command, deadline)) => projects::run(command, deadline),
                Err(problem) => verb_usage_error(&verb_name, problem),
            }
        }
        [Some("status"), Some("serve")] => status_page::serve(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("storage"), ..] => storage::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("usage"), ..] => match usage::parse(&arguments[1..]) {
            Ok(command) => usage::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("session"), Some("review"), ..] => sessions::review(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("session"), ..] => match sessions::parse(&arguments[1..]) {
            Ok(command) => {
                let is_list = matches!(command, cockpit_protocol::Command::SessionList { .. });
                let code = sessions::run(command);
                if is_list && code == ExitCode::SUCCESS {
                    update::notice_if_due();
                }
                code
            }
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("daemon"), Some("install")] => daemon_install::run(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("version"), ..] => version::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("todo"), ..] => match todo::parse(&arguments[1..]) {
            Ok(request) => todo::run(request),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("workflow"), ..] => match workflow::parse(&arguments[1..]) {
            Ok(request) => workflow::run(request),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("check"), ..] => match check::parse(&arguments[1..]) {
            Ok(request) => check::run(request),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("resources"), ..] => match resources::parse(&arguments[1..]) {
            Ok(command) => resources::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("queue"), ..] => match queue::parse(&arguments[1..]) {
            Ok(command) => queue::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("provider"), Some("credential")] => credentials::provider(&arguments[2..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("provider"), ..] => match sessions::parse_provider(&arguments[1..]) {
            Ok(command) => sessions::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("skills"), ..] => skills::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("sandbox"), ..] => match sessions::parse_sandbox(&arguments[1..]) {
            Ok(command) => sessions::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("logs"), ..] => match logs::parse(&arguments[1..]) {
            Ok(command) => logs::run(command),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("desktop-session"), ..] => match desktop_session::parse(&arguments[1..]) {
            Ok(()) => desktop_session::import(),
            Err(problem) => verb_usage_error(&verb_name, problem),
        },
        [Some("doctor"), ..] => {
            let code = doctor::run(&arguments[1..])
                .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem));
            update::notice_if_due();
            code
        }
        [Some("update"), ..] => update::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("upgrade"), ..] => update::upgrade::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("tui"), ..] => tui::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("notify"), ..] => notify::run(&arguments[1..])
            .unwrap_or_else(|problem| verb_usage_error(&verb_name, problem)),
        [Some("--help" | "-h"), ..] => usage_error(None),
        _ if is_verb_of_usage(&verb_name) => usage_error(None),
        _ => unknown_verb_error(&verb_name),
    }
}

/// Writes and flushes `text` so a closed reader (`cockpit ... | head`) surfaces here, at the
/// write. Rust ignores SIGPIPE, so `print!` would panic; this exits 141 instead, the status a
/// shell reports for a writer SIGPIPE ended (#275). Any other write failure exits 1 naming it.
fn write_stdout(text: std::fmt::Arguments) {
    let written = {
        let mut stdout = std::io::stdout().lock();
        stdout.write_fmt(text).and_then(|()| stdout.flush())
    };
    let Err(error) = written else {
        return;
    };
    if error.kind() == std::io::ErrorKind::BrokenPipe {
        std::process::exit(141);
    }
    // `eprintln!` would panic if stderr is broken too; exit 1 still reports the failure.
    let _ = writeln!(std::io::stderr(), "torlek: cannot write to stdout: {error}");
    std::process::exit(1);
}

/// Exit 2 with the whole usage, after naming the rejected argument when there is one. For a
/// mistake inside a known verb, [`verb_usage_error`] prints only that verb's lines (#770).
fn usage_error(problem: Option<String>) -> ExitCode {
    if let Some(problem) = problem {
        eprintln!("torlek: {problem}");
    }
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

/// Exit 2 with one line for a first word that is no verb, instead of the whole usage an agent
/// pays about 1.5k tokens for on each such mistake (#1337).
fn unknown_verb_error(word: &str) -> ExitCode {
    eprintln!(
        "torlek: unknown verb {word:?}; `torlek` alone lists the verbs, `torlek version` the release"
    );
    ExitCode::from(2)
}

/// The lines of `USAGE` that belong to `verb`, indented text trimmed.
fn usage_lines_of(verb: &str) -> Vec<&'static str> {
    USAGE
        .lines()
        .skip(1)
        .filter(|line| line.split_whitespace().nth(1) == Some(verb))
        .map(str::trim_start)
        .collect()
}

/// Whether `word` is a verb of `USAGE` whose arguments did not match any arm above.
fn is_verb_of_usage(word: &str) -> bool {
    !usage_lines_of(word).is_empty()
}

/// Exit 2 naming the rejected argument, then only the lines of `USAGE` for `verb` and a pointer
/// to the whole list: the whole usage is about 5 KB an agent pays for on every mistake (#770).
/// A verb with no line of its own prints the whole usage, the safe default a human will notice.
fn verb_usage_error(verb: &str, problem: String) -> ExitCode {
    eprintln!("torlek: {problem}");
    let verb_lines = usage_lines_of(verb);
    if verb_lines.is_empty() {
        eprintln!("{USAGE}");
    } else {
        eprintln!("usage: {}", verb_lines.join("\n       "));
        eprintln!("`torlek` alone lists every verb");
    }
    ExitCode::from(2)
}

/// Has the running daemon re-read the owner's file and apply its session settings (#354);
/// prints each one it applies, and the value it replaced when that differs.
fn config_reload(arguments: &[OsString]) -> ExitCode {
    if let Some(argument) = arguments.first() {
        return verb_usage_error(
            "config",
            format!("unknown argument {}", argument.to_string_lossy()),
        );
    }
    match daemon::request(
        cockpit_protocol::Command::ConfigReload,
        daemon::CONTROL_DEADLINE,
    ) {
        Ok(cockpit_protocol::Reply::ConfigReloaded { settings }) => {
            for setting in settings {
                if setting.value == setting.before {
                    outln!("{} = {}", setting.key, setting.value);
                } else {
                    outln!(
                        "{} = {}  # was {}",
                        setting.key,
                        setting.value,
                        setting.before
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Ok(other) => daemon::unexpected(&other),
        Err(code) => code,
    }
}

/// Prints every effective configuration value with its source; reads files only.
fn config_show(flags: &[OsString]) -> ExitCode {
    let mut flags = flags.iter();
    let mut project_dir: Option<PathBuf> = None;
    let mut overrides = Vec::new();
    while let Some(flag) = flags.next() {
        let flag_name = flag.to_string_lossy();
        let is_project = match &*flag_name {
            "--project" => true,
            "--set" => false,
            _ => return verb_usage_error("config", format!("unknown argument {flag_name}")),
        };
        let Some(value) = flags
            .next()
            .filter(|value| !value.to_string_lossy().starts_with("--"))
        else {
            return verb_usage_error("config", format!("{flag_name} needs a value"));
        };
        if is_project {
            if project_dir.is_some() {
                return verb_usage_error("config", "--project given twice".to_string());
            }
            project_dir = Some(PathBuf::from(value));
        } else {
            let Some(value) = value.to_str() else {
                return verb_usage_error(
                    "config",
                    format!("--set {}: not UTF-8", value.to_string_lossy()),
                );
            };
            overrides.push(value.to_string());
        }
    }

    match cockpit_config::load(&profile::environment(), project_dir.as_deref(), &overrides) {
        Ok(config) => {
            out!("{}", cockpit_config::render(&config));
            // The daemon read the file at its start (#354); stdout stays the values alone.
            eprintln!(
                "torlek: a running daemon applies a changed agents.sandbox, agents.project_sandbox, \
                 agents.desktop_session, sessions.idle_sleep_after_minutes or \
                 sessions.asleep_expiry_days after \
                 `torlek config reload`, and start files from its next start"
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("torlek: {error}");
            ExitCode::FAILURE
        }
    }
}
