//! Owns the effective configuration and where each value came from: XDG layout, owner
//! settings, precedence, provenance and start-file change detection (report 09).
//!
//! Precedence, lowest first: product defaults, the owner's `config.toml`, the project's
//! `.torlek/config.toml` (only settings that describe the project), `--set` overrides.
//! A project file that sets an owner setting fails: repository configuration describes
//! requirements, owner settings grant.

mod accounts;
mod container_ports;
mod github_token;
mod layout;
mod memory;
mod notify;
mod profile;
mod provider_credential;
mod services;
mod show;
mod skill_pack;
mod start_files;
mod storage;
mod token_file;
mod usage;
pub use accounts::{AccountSettings, DEFAULT_ACCOUNT};
pub use container_ports::{
    COMPOSE_PROJECT_VARIABLE, PORT_BASE_VARIABLE, PORT_BLOCK_SIZE, PORT_BLOCKS,
    PORT_COUNT_VARIABLE, PORT_VARIABLE_PREFIX, PortBlock, compose_project_name,
    is_container_port_variable, port_variable,
};
pub use memory::MemorySettings;
pub use notify::{AWAY_HOLD, NOTIFY_EVENTS, NotifyEvents, NotifySettings};
pub use services::{Service, ServiceEndpoint};
pub use skill_pack::SkillPackSettings;
pub use storage::StorageSettings;
pub use usage::{Economy, Pacing, UsageSettings};

use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use toml::Spanned;

pub use github_token::{
    GITHUB_API_TOKENS_DIR, GITHUB_TOKEN_VARIABLE, GITHUB_TOKEN_VARIABLES, GITHUB_TOKENS_DIR,
    GithubToken, GithubTokenState, github_api_token_file, github_token_file, github_token_state,
    read_github_token, save_github_token,
};
pub use layout::{AGENT_SOCKET, AGENT_SOCKET_DIR, DAEMON_SOCKET, Environment, Layout};
pub use profile::{
    Build, DEFAULT_PROFILE, DEVELOPMENT_PROFILE, MANIFEST_IN_PREFIX, PROFILE_VARIABLE, Profile,
    ProfileChoice, release_manifest, resolve_profile,
};
pub use provider_credential::{
    AccountCredentialState, AccountLoginState, PROVIDER_CREDENTIALS_DIR, ProviderCredential,
    ProviderCredentialError, ProviderCredentialState, account_credentials_dir,
    credential_variable_to_save, provider_credential_state, provider_credentials_dir,
    read_provider_credential, save_provider_credential,
};
pub use show::{SANDBOX_KEY, SessionSettings, UNSET, project_sandbox_key, render};
pub use start_files::{FileState, KNOWN_PROVIDERS, RecordedFile, StartFile, StartFileSnapshot};
pub use token_file::{TokenFileError, TokenWriteError, remove_secret_file, token_file_mode};

/// Where the project's own configuration lives, relative to the project directory.
pub const PROJECT_CONFIG_FILE: &str = ".torlek/config.toml";

/// The settings `--set key=value` accepts; values are TOML (`--set 'projects.trusted=["/p"]'`).
pub const OVERRIDABLE_KEYS: [&str; 2] = ["projects.trusted", "workflow.preset"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    ProductDefault,
    Environment(&'static str),
    /// The variable is set to a relative path, which the XDG spec says to ignore; the
    /// product default applies.
    IgnoredEnvironment(&'static str),
    /// The variable is set to a relative path and nothing replaces it.
    InvalidEnvironment(&'static str),
    EnvironmentUnset(&'static str),
    UserFile {
        path: PathBuf,
        line: usize,
    },
    ProjectFile {
        path: PathBuf,
        line: usize,
    },
    CommandLine,
    /// A command-line flag other than `--set`, such as `--profile`.
    Flag(&'static str),
    /// The name the program was started as: `cockpit-next` selects profile `next`.
    CommandName,
    /// What a build outside a release bundle runs, with the variable it ignored if any.
    DevelopmentBuild {
        ignored: Option<&'static str>,
    },
}

impl fmt::Display for Source {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProductDefault => write!(formatter, "product default"),
            Self::Environment(variable) => write!(formatter, "environment ${variable}"),
            Self::IgnoredEnvironment(variable) => write!(
                formatter,
                "product default; ${variable} ignored: not an absolute path"
            ),
            Self::InvalidEnvironment(variable) => {
                write!(formatter, "${variable} ignored: not an absolute path")
            }
            Self::EnvironmentUnset(variable) => write!(formatter, "${variable} is not set"),
            Self::UserFile { path, line } => {
                write!(formatter, "user config {}:{line}", path.display())
            }
            Self::ProjectFile { path, line } => {
                write!(formatter, "project config {}:{line}", path.display())
            }
            Self::CommandLine => write!(formatter, "command line --set"),
            Self::Flag(flag) => write!(formatter, "command line {flag}"),
            Self::CommandName => write!(formatter, "command name"),
            Self::DevelopmentBuild { ignored: None } => {
                write!(formatter, "development build default")
            }
            Self::DevelopmentBuild {
                ignored: Some(variable),
            } => write!(
                formatter,
                "development build default; ${variable} ignored: a development build reaches \
                 the default profile only with --profile torlek"
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sourced<T> {
    pub value: T,
    pub source: Source,
}

impl<T> Sourced<T> {
    pub fn new(value: T, source: Source) -> Self {
        Self { value, source }
    }
}

#[derive(Clone, Debug)]
pub struct ConfigFile {
    pub path: PathBuf,
    pub is_present: bool,
}

#[derive(Clone, Debug)]
pub struct EffectiveConfig {
    pub storage: StorageSettings,
    /// What the daemon and its tmux server may hold in memory (#406).
    pub memory: MemorySettings,
    /// Which events `torlek notify` tells on the desktop and with a sound (#62, #682), and
    /// what holds them.
    pub notify: NotifySettings,
    /// How often the daemon reads plan windows and when they alert (#58).
    pub usage: UsageSettings,
    /// Each provider's accounts, in the order a sandboxed launch tries them (#59).
    pub accounts: AccountSettings,
    /// The optional skill pack and which of its skills agents get (#786).
    pub skill_pack: SkillPackSettings,
    pub layout: Layout,
    pub user_file: ConfigFile,
    pub project_file: Option<ConfigFile>,
    /// Projects whose own skills and guidance may load (owner decision, report 09).
    pub trusted_projects: Sourced<Vec<PathBuf>>,
    /// The workflow preset the project asks for; workflows validate the name.
    pub workflow_preset: Sourced<Option<String>>,
    pub start_files: Vec<Sourced<StartFile>>,
    /// The project sessions' blocker reports go to (owner setting, #38).
    pub tasks_blocker_project: Sourced<Option<String>>,
    /// Open items one project's sessions may have filed in another project's list.
    pub tasks_cross_project_open_max: Sourced<u32>,
    /// How long an agent waits at its prompt before its session sleeps.
    pub idle_sleep_after: Sourced<Duration>,
    /// How long a session may sleep before it ends.
    pub asleep_expiry: Sourced<Duration>,
    /// Whether launched agents reach the owner's desktop session (#305).
    pub agents_desktop_session: Sourced<DesktopSession>,
    /// Whether launched agents run in the sandbox (#61); only the owner turns it off.
    pub agents_sandbox: Sourced<AgentSandbox>,
    /// The projects whose mode is not `agents_sandbox`, by project name (#1520);
    /// [`EffectiveConfig::sandbox_of`] reads both.
    pub agents_project_sandbox: BTreeMap<String, Sourced<AgentSandbox>>,
    /// Whether approved runs are confined (#1387); only the owner turns it off.
    pub agents_confined_runs: Sourced<ConfinedRuns>,
    /// Whether the TUI rings the terminal bell when a session needs the owner (#682).
    pub tui_attention_bell: Sourced<bool>,
    /// Below this many columns, the TUI takes its one-column phone layout (#855); 0 never.
    pub tui_phone_below_columns: Sourced<u16>,
    /// The checks the project declares, in its order: what Cockpit runs and a gate requires.
    pub checks: Vec<Sourced<Check>>,
    /// The host services the project declares (#880), in its order: what a sandboxed
    /// session's launcher forwards once the owner allows each.
    pub services: Vec<Sourced<Service>>,
    /// Where the project expects its work to run (`[execution] environment`); unset asks for
    /// nothing. Readiness compares it with what the owner granted and the host has (#50).
    pub execution_environment: Sourced<Option<ExecutionEnvironment>>,
    /// What one agent's work in the project needs reserved (`[needs]`); unset asks for nothing.
    pub needs: Sourced<Option<ProjectNeeds>>,
    /// The result files the project's work is expected to produce (`[results] artifacts`),
    /// relative to the checkout.
    pub result_artifacts: Sourced<Vec<String>>,
}

/// Where a project expects its work to run (report 09). It describes a requirement: a
/// project that expects `native` work still runs sandboxed until the owner turns the sandbox
/// off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionEnvironment {
    /// Directly on the host, with the owner's rights.
    Native,
    /// Inside Cockpit's sandbox.
    Sandbox,
    /// In containers of a Docker engine.
    Docker,
}

impl ExecutionEnvironment {
    pub const ALL: [ExecutionEnvironment; 3] = [Self::Native, Self::Sandbox, Self::Docker];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Sandbox => "sandbox",
            Self::Docker => "docker",
        }
    }
}

/// What one agent's work in the project needs reserved, in `cockpit-resource-admission`'s
/// units; `0` asks for none of that resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectNeeds {
    /// Thousandths of one CPU.
    pub cpu_millis: u64,
    pub memory_mib: u64,
}

/// Whether a launched agent gets the owner's display and session bus variables. The one
/// named opt-out (#305): the owner's `agents.desktop_session` selects it today, a sandbox
/// profile later (#61). The session bus can start units outside the agent's containment.
/// `withheld` is the product default (#833): the native sandbox, on by default, refuses a launch
/// that would share them, so `shared` is the owner's choice, for an unsandboxed agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DesktopSession {
    /// The agent gets the variables the daemon has, as #303 decided, when the owner writes it.
    Shared,
    /// The agent gets none of them.
    Withheld,
}

impl DesktopSession {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Withheld => "withheld",
        }
    }
}

/// What `agents.sandbox = "off"` gives up, said wherever Torlek warns about it (#729). The
/// sandbox is what keeps an agent off the host-only socket.
pub const UNSANDBOXED_RISK: &str = "an unsandboxed agent can reach the owner socket and act \
    as the owner, so Torlek's grants only hold under the sandbox";

/// Whether a launched agent runs in the sandbox (#61). The product default is `required`
/// (#833): every launch runs in Torlek's native sandbox (#829) and is refused on a host
/// without one, never run unsandboxed. `off` is the owner's rollback, logged at every
/// launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentSandbox {
    /// Every launch goes through the native sandbox; one it cannot enforce is refused, and
    /// on a host without the sandbox every launch is.
    Required,
    /// Agents run unsandboxed, with the owner's rights.
    Off,
}

impl AgentSandbox {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Off => "off",
        }
    }
}

/// Whether an approved run is confined (#1387): `required`, the product default, runs each
/// in its own systemd user service with no network, its checkout the one folder it writes
/// and the owner's secrets hidden, and refuses it on a host that cannot; `off` is the
/// owner's one named opt-out, which runs it with the owner's rights.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfinedRuns {
    Required,
    Off,
}

impl ConfinedRuns {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Off => "off",
        }
    }
}

/// A check a project declares (report 09): its own runner (Cargo, Make, ...) stays the source
/// of truth; Cockpit runs the command and records what it found. `cockpit-verification`
/// validates the fields when the check runs or a gate is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// What a gate requires it by, unique in the project.
    pub name: String,
    /// A shell command line.
    pub command: String,
    /// Relative to the checkout; `.` (the default) is its root.
    pub working_directory: String,
    /// Where it runs; `sandbox` by default (#862): under `agents.sandbox = "off"` a check of
    /// any environment but `docker` runs on the host.
    pub environment: String,
    /// The files it covers, relative to the checkout: a change to one makes its result stale.
    pub artifacts: Vec<String>,
    /// The image a `docker` check runs in (#352); only a docker check names one, and it
    /// must, pinned by its digest (`name@sha256:...`, #1392), so a changed image is a
    /// changed definition.
    pub image: Option<String>,
}

impl EffectiveConfig {
    pub fn declared_start_files(&self) -> Vec<StartFile> {
        self.start_files
            .iter()
            .map(|start_file| start_file.value.clone())
            .collect()
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Home(String),
    Read {
        path: PathBuf,
        error: String,
    },
    Parse {
        origin: String,
        message: String,
    },
    OwnerOnly {
        key: &'static str,
        source: Source,
    },
    Invalid {
        key: String,
        source: Source,
        reason: String,
    },
    Override {
        argument: String,
        reason: String,
    },
    ProjectDir {
        path: PathBuf,
        reason: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Home(reason) => write!(formatter, "{reason}"),
            Self::Read { path, error } => write!(formatter, "{}: {error}", path.display()),
            Self::Parse { origin, message } => write!(formatter, "{origin}: {message}"),
            Self::OwnerOnly { key, source } => write!(
                formatter,
                "{source}: `{key}` is an owner setting; project configuration describes the \
                 project and cannot set it"
            ),
            Self::Invalid {
                key,
                source,
                reason,
            } => write!(formatter, "{source}: `{key}` {reason}"),
            Self::Override { argument, reason } => {
                write!(formatter, "--set {argument}: {reason}")
            }
            Self::ProjectDir { path, reason } => {
                write!(formatter, "project {}: {reason}", path.display())
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// One configuration file's settings, before precedence. Unknown keys fail with their line.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    storage: Option<Spanned<storage::StorageTable>>,
    memory: Option<Spanned<memory::MemoryTable>>,
    projects: Option<Spanned<ProjectsTable>>,
    workflow: Option<WorkflowTable>,
    start_files: Option<Spanned<Vec<Spanned<StartFileEntry>>>>,
    tasks: Option<Spanned<TasksTable>>,
    sessions: Option<Spanned<SessionsTable>>,
    agents: Option<Spanned<AgentsTable>>,
    tui: Option<Spanned<TuiTable>>,
    notify: Option<Spanned<notify::NotifyTable>>,
    usage: Option<Spanned<usage::UsageTable>>,
    accounts: Option<Spanned<accounts::AccountsTable>>,
    skill_pack: Option<Spanned<skill_pack::SkillPackTable>>,
    checks: Option<Spanned<Vec<Spanned<CheckEntry>>>>,
    services: Option<Spanned<Vec<Spanned<services::ServiceEntry>>>>,
    execution: Option<Spanned<ExecutionTable>>,
    needs: Option<Spanned<NeedsTable>>,
    results: Option<Spanned<ResultsTable>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionTable {
    environment: Option<Spanned<ExecutionEnvironment>>,
}

/// `u64` keeps a negative value a parse error with its line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NeedsTable {
    cpu_millis: Option<u64>,
    memory_mib: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultsTable {
    artifacts: Option<Spanned<Vec<String>>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentsTable {
    desktop_session: Option<Spanned<DesktopSession>>,
    sandbox: Option<Spanned<AgentSandbox>>,
    project_sandbox: Option<BTreeMap<String, Spanned<AgentSandbox>>>,
    confined_runs: Option<Spanned<ConfinedRuns>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TuiTable {
    attention_bell: Option<Spanned<bool>>,
    /// `i64` keeps a negative or huge value an error with its line rather than a parse error.
    phone_below_columns: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckEntry {
    name: String,
    command: String,
    working_directory: Option<String>,
    environment: Option<String>,
    #[serde(default)]
    artifacts: Vec<String>,
    image: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectsTable {
    trusted: Option<Spanned<Vec<String>>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkflowTable {
    preset: Option<Spanned<String>>,
}

/// Whole minutes and days: `u32` keeps a negative or huge value a parse error with its line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionsTable {
    idle_sleep_after_minutes: Option<Spanned<u32>>,
    asleep_expiry_days: Option<Spanned<u32>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TasksTable {
    blocker_project: Option<Spanned<String>>,
    cross_project_open_max: Option<Spanned<i64>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StartFileEntry {
    label: String,
    path: String,
    providers: Vec<String>,
}

/// The file a layer came from; `--set` overrides have none.
enum LayerOrigin {
    User(PathBuf),
    Project(PathBuf),
    CommandLine,
}

struct Layer {
    origin: LayerOrigin,
    text: String,
    settings: SettingsFile,
}

impl Layer {
    fn source_at(&self, span: std::ops::Range<usize>) -> Source {
        let line = self.text[..span.start].matches('\n').count() + 1;
        match &self.origin {
            LayerOrigin::User(path) => Source::UserFile {
                path: path.clone(),
                line,
            },
            LayerOrigin::Project(path) => Source::ProjectFile {
                path: path.clone(),
                line,
            },
            LayerOrigin::CommandLine => Source::CommandLine,
        }
    }
}

/// Resolves the effective configuration. `project_dir` adds that project's own file;
/// `overrides` are `key=value` arguments, applied in order after every file.
pub fn load(
    environment: &Environment,
    project_dir: Option<&Path>,
    overrides: &[String],
) -> Result<EffectiveConfig, ConfigError> {
    let home = environment.home_dir()?;
    let layout = Layout::resolve(environment, &home);

    let mut layers = Vec::new();
    let (user_file, user_layer) =
        read_layer(layout.user_config_file(), LayerOrigin::User, "user config")?;
    if let Some(layer) = &user_layer {
        reject_project_settings(layer)?;
    }
    layers.extend(user_layer);

    let mut project_file = None;
    if let Some(project_dir) = project_dir {
        if !project_dir.is_dir() {
            return Err(ConfigError::ProjectDir {
                path: project_dir.to_path_buf(),
                reason: "not a directory".to_string(),
            });
        }
        let (file, project_layer) = read_layer(
            project_dir.join(PROJECT_CONFIG_FILE),
            LayerOrigin::Project,
            "project config",
        )?;
        project_file = Some(file);
        if let Some(layer) = project_layer {
            reject_owner_settings(&layer)?;
            layers.push(layer);
        }
    }

    for argument in overrides {
        layers.push(override_layer(argument)?);
    }

    Ok(EffectiveConfig {
        storage: storage::settings(&layers)?,
        memory: memory::settings(&layers)?,
        notify: notify::settings(&layers)?,
        usage: usage::settings(&layers)?,
        accounts: accounts::settings(&layers)?,
        skill_pack: skill_pack::settings(&layers),
        layout,
        user_file,
        project_file,
        trusted_projects: trusted_projects(&layers, &home)?,
        workflow_preset: workflow_preset(&layers)?,
        start_files: start_files(&layers, &home)?,
        tasks_blocker_project: tasks_blocker_project(&layers)?,
        tasks_cross_project_open_max: tasks_cross_project_open_max(&layers)?,
        tui_phone_below_columns: tui_phone_below_columns(&layers)?,
        idle_sleep_after: idle_sleep_after(&layers)?,
        asleep_expiry: asleep_expiry(&layers)?,
        agents_desktop_session: agents_desktop_session(&layers),
        agents_sandbox: agents_sandbox(&layers),
        agents_project_sandbox: agents_project_sandbox(&layers)?,
        agents_confined_runs: agents_confined_runs(&layers),
        tui_attention_bell: tui_attention_bell(&layers),
        checks: checks(&layers)?,
        services: services::services(&layers)?,
        execution_environment: execution_environment(&layers),
        needs: needs(&layers)?,
        result_artifacts: result_artifacts(&layers)?,
    })
}

/// Reads and parses a configuration file; an absent file is no layer, not an error.
fn read_layer(
    path: PathBuf,
    origin: fn(PathBuf) -> LayerOrigin,
    description: &str,
) -> Result<(ConfigFile, Option<Layer>), ConfigError> {
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let file = ConfigFile {
                path,
                is_present: false,
            };
            return Ok((file, None));
        }
        Err(error) => {
            return Err(ConfigError::Read {
                path,
                error: error.to_string(),
            });
        }
    };
    let settings = toml::from_str(&text).map_err(|error| ConfigError::Parse {
        origin: format!("{description} {}", path.display()),
        message: error.to_string(),
    })?;
    let file = ConfigFile {
        path: path.clone(),
        is_present: true,
    };
    Ok((
        file,
        Some(Layer {
            origin: origin(path),
            text,
            settings,
        }),
    ))
}

fn reject_owner_settings(layer: &Layer) -> Result<(), ConfigError> {
    // Exhaustive on purpose: a new setting must be classified here as owner or describing.
    let SettingsFile {
        storage,
        memory,
        projects,
        start_files,
        tasks,
        sessions,
        agents,
        tui,
        notify,
        usage,
        accounts,
        skill_pack,
        workflow: _,
        checks: _,
        services: _,
        execution: _,
        needs: _,
        results: _,
    } = &layer.settings;
    if let Some(storage) = storage {
        return Err(ConfigError::OwnerOnly {
            key: "storage",
            source: layer.source_at(storage.span()),
        });
    }
    if let Some(memory) = memory {
        return Err(ConfigError::OwnerOnly {
            key: "memory",
            source: layer.source_at(memory.span()),
        });
    }
    if let Some(tasks) = tasks {
        return Err(ConfigError::OwnerOnly {
            key: "tasks",
            source: layer.source_at(tasks.span()),
        });
    }
    if let Some(projects) = projects {
        return Err(ConfigError::OwnerOnly {
            key: "projects",
            source: layer.source_at(projects.span()),
        });
    }
    if let Some(start_files) = start_files {
        return Err(ConfigError::OwnerOnly {
            key: "start_files",
            source: layer.source_at(start_files.span()),
        });
    }
    if let Some(sessions) = sessions {
        return Err(ConfigError::OwnerOnly {
            key: "sessions",
            source: layer.source_at(sessions.span()),
        });
    }
    if let Some(agents) = agents {
        return Err(ConfigError::OwnerOnly {
            key: "agents",
            source: layer.source_at(agents.span()),
        });
    }
    if let Some(tui) = tui {
        return Err(ConfigError::OwnerOnly {
            key: "tui",
            source: layer.source_at(tui.span()),
        });
    }
    if let Some(notify) = notify {
        return Err(ConfigError::OwnerOnly {
            key: "notify",
            source: layer.source_at(notify.span()),
        });
    }
    if let Some(usage) = usage {
        return Err(ConfigError::OwnerOnly {
            key: "usage",
            source: layer.source_at(usage.span()),
        });
    }
    if let Some(accounts) = accounts {
        return Err(ConfigError::OwnerOnly {
            key: "accounts",
            source: layer.source_at(accounts.span()),
        });
    }
    if let Some(skill_pack) = skill_pack {
        return Err(ConfigError::OwnerOnly {
            key: "skill_pack",
            source: layer.source_at(skill_pack.span()),
        });
    }
    Ok(())
}

/// The owner's file declares none of a project's own settings: they would apply to every
/// project.
fn reject_project_settings(layer: &Layer) -> Result<(), ConfigError> {
    let settings = &layer.settings;
    let declared = [
        ("checks", settings.checks.as_ref().map(Spanned::span)),
        ("services", settings.services.as_ref().map(Spanned::span)),
        ("execution", settings.execution.as_ref().map(Spanned::span)),
        ("needs", settings.needs.as_ref().map(Spanned::span)),
        ("results", settings.results.as_ref().map(Spanned::span)),
    ];
    if let Some((key, span)) = declared
        .into_iter()
        .find_map(|(key, span)| Some((key, span?)))
    {
        return Err(ConfigError::Invalid {
            key: key.to_string(),
            source: layer.source_at(span),
            reason: "describes a project; declare it in the project's .torlek/config.toml"
                .to_string(),
        });
    }
    Ok(())
}

fn override_layer(argument: &str) -> Result<Layer, ConfigError> {
    let fail = |reason: &str| ConfigError::Override {
        argument: argument.to_string(),
        reason: reason.to_string(),
    };
    let Some((key, value)) = argument.split_once('=') else {
        return Err(fail("expected key=value"));
    };
    let key = key.trim();
    if !OVERRIDABLE_KEYS.contains(&key) {
        return Err(fail(&format!(
            "unknown key `{key}`; --set accepts {}",
            OVERRIDABLE_KEYS.join(", ")
        )));
    }
    // One line keeps the value from smuggling in other keys or tables.
    if value.contains(['\n', '\r']) {
        return Err(fail("the value must be on one line"));
    }
    let text = format!("{key} = {value}");
    let settings = toml::from_str(&text).map_err(|error| fail(&error.to_string()))?;
    Ok(Layer {
        origin: LayerOrigin::CommandLine,
        text,
        settings,
    })
}

/// `~` and `~/…` expand to `$HOME`. The result must be absolute without `..`, so a path
/// reads as the directory it names, and is normalized (`.` and trailing `/` dropped) so
/// callers can compare paths by equality.
fn expand_path(raw: &str, home: &Path) -> Result<PathBuf, String> {
    let path = match raw.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) => match rest.strip_prefix('/') {
            Some(relative) => home.join(relative),
            None => PathBuf::from(raw),
        },
        None => PathBuf::from(raw),
    };
    if !path.is_absolute() {
        return Err(format!("{raw:?} is not an absolute path"));
    }
    if path.components().any(|part| part == Component::ParentDir) {
        return Err(format!("{raw:?} contains `..`"));
    }
    Ok(path.components().collect())
}

fn trusted_projects(layers: &[Layer], home: &Path) -> Result<Sourced<Vec<PathBuf>>, ConfigError> {
    let mut trusted = Sourced::new(Vec::new(), Source::ProductDefault);
    for layer in layers {
        let Some(raw_paths) = layer
            .settings
            .projects
            .as_ref()
            .and_then(|projects| projects.get_ref().trusted.as_ref())
        else {
            continue;
        };
        let source = layer.source_at(raw_paths.span());
        let paths = raw_paths
            .get_ref()
            .iter()
            .map(|raw| {
                expand_path(raw, home).map_err(|reason| ConfigError::Invalid {
                    key: "projects.trusted".to_string(),
                    source: source.clone(),
                    reason: format!("entry {reason}"),
                })
            })
            .collect::<Result<_, _>>()?;
        trusted = Sourced::new(paths, source);
    }
    Ok(trusted)
}

fn workflow_preset(layers: &[Layer]) -> Result<Sourced<Option<String>>, ConfigError> {
    let mut preset = Sourced::new(None, Source::ProductDefault);
    for layer in layers {
        let Some(name) = layer
            .settings
            .workflow
            .as_ref()
            .and_then(|workflow| workflow.preset.as_ref())
        else {
            continue;
        };
        let source = layer.source_at(name.span());
        if name.get_ref().trim().is_empty() {
            return Err(ConfigError::Invalid {
                key: "workflow.preset".to_string(),
                source,
                reason: "is empty".to_string(),
            });
        }
        preset = Sourced::new(Some(name.get_ref().clone()), source);
    }
    Ok(preset)
}

/// Product default for [`EffectiveConfig::tasks_cross_project_open_max`].
pub const CROSS_PROJECT_OPEN_MAX: u32 = 3;

fn tasks_blocker_project(layers: &[Layer]) -> Result<Sourced<Option<String>>, ConfigError> {
    let mut project = Sourced::new(None, Source::ProductDefault);
    for layer in layers {
        let Some(name) = layer
            .settings
            .tasks
            .as_ref()
            .and_then(|tasks| tasks.get_ref().blocker_project.as_ref())
        else {
            continue;
        };
        let source = layer.source_at(name.span());
        if name.get_ref().trim().is_empty() {
            return Err(ConfigError::Invalid {
                key: "tasks.blocker_project".to_string(),
                source,
                reason: "is empty".to_string(),
            });
        }
        project = Sourced::new(Some(name.get_ref().clone()), source);
    }
    Ok(project)
}

fn tasks_cross_project_open_max(layers: &[Layer]) -> Result<Sourced<u32>, ConfigError> {
    let mut cap = Sourced::new(CROSS_PROJECT_OPEN_MAX, Source::ProductDefault);
    for layer in layers {
        let Some(value) = layer
            .settings
            .tasks
            .as_ref()
            .and_then(|tasks| tasks.get_ref().cross_project_open_max.as_ref())
        else {
            continue;
        };
        let source = layer.source_at(value.span());
        let value = u32::try_from(*value.get_ref()).map_err(|_| ConfigError::Invalid {
            key: "tasks.cross_project_open_max".to_string(),
            source: source.clone(),
            reason: "must be a whole number from 0".to_string(),
        })?;
        cap = Sourced::new(value, source);
    }
    Ok(cap)
}

/// Product default for [`EffectiveConfig::tui_phone_below_columns`]: an iPhone in portrait
/// gives an SSH terminal about 45 columns, a desktop terminal well over 60.
pub const PHONE_BELOW_COLUMNS: u16 = 60;

fn tui_phone_below_columns(layers: &[Layer]) -> Result<Sourced<u16>, ConfigError> {
    let mut columns = Sourced::new(PHONE_BELOW_COLUMNS, Source::ProductDefault);
    for layer in layers {
        let Some(value) = layer
            .settings
            .tui
            .as_ref()
            .and_then(|tui| tui.get_ref().phone_below_columns.as_ref())
        else {
            continue;
        };
        let source = layer.source_at(value.span());
        let value = u16::try_from(*value.get_ref()).map_err(|_| ConfigError::Invalid {
            key: "tui.phone_below_columns".to_string(),
            source: source.clone(),
            reason: format!("must be a whole number from 0 to {}", u16::MAX),
        })?;
        columns = Sourced::new(value, source);
    }
    Ok(columns)
}

/// The current cockpit's `idle-sleep-after`: 60 minutes by default, 30 at least.
pub(crate) const IDLE_SLEEP_AFTER_MINUTES: Bound = Bound {
    key: "sessions.idle_sleep_after_minutes",
    default: 60,
    minimum: 30,
    unit: "minutes",
    seconds_per_unit: 60,
};

/// The current cockpit's fixed 7-day expiry; less than a day would end a session its owner
/// put to sleep for the night.
pub(crate) const ASLEEP_EXPIRY_DAYS: Bound = Bound {
    key: "sessions.asleep_expiry_days",
    default: 7,
    minimum: 1,
    unit: "days",
    seconds_per_unit: 86_400,
};

/// A whole number of `unit`s with a product default and a minimum.
pub(crate) struct Bound {
    key: &'static str,
    default: u32,
    minimum: u32,
    unit: &'static str,
    seconds_per_unit: u64,
}

impl Bound {
    fn duration(&self, count: u32) -> Duration {
        Duration::from_secs(u64::from(count) * self.seconds_per_unit)
    }

    /// The whole units in `duration`, as the owner wrote them.
    pub(crate) fn count(&self, duration: Duration) -> u64 {
        duration.as_secs() / self.seconds_per_unit
    }

    /// The last layer's value, checked against the minimum.
    fn resolve(
        &self,
        layers: &[Layer],
        value_in: fn(&SessionsTable) -> Option<&Spanned<u32>>,
    ) -> Result<Sourced<Duration>, ConfigError> {
        let mut resolved = Sourced::new(self.duration(self.default), Source::ProductDefault);
        for layer in layers {
            let Some(count) = layer
                .settings
                .sessions
                .as_ref()
                .and_then(|sessions| value_in(sessions.get_ref()))
            else {
                continue;
            };
            let source = layer.source_at(count.span());
            if *count.get_ref() < self.minimum {
                return Err(ConfigError::Invalid {
                    key: self.key.to_string(),
                    source,
                    reason: format!("must be at least {} {}", self.minimum, self.unit),
                });
            }
            resolved = Sourced::new(self.duration(*count.get_ref()), source);
        }
        Ok(resolved)
    }
}

fn idle_sleep_after(layers: &[Layer]) -> Result<Sourced<Duration>, ConfigError> {
    IDLE_SLEEP_AFTER_MINUTES.resolve(layers, |sessions| {
        sessions.idle_sleep_after_minutes.as_ref()
    })
}

fn asleep_expiry(layers: &[Layer]) -> Result<Sourced<Duration>, ConfigError> {
    ASLEEP_EXPIRY_DAYS.resolve(layers, |sessions| sessions.asleep_expiry_days.as_ref())
}

fn agents_desktop_session(layers: &[Layer]) -> Sourced<DesktopSession> {
    let mut resolved = Sourced::new(DesktopSession::Withheld, Source::ProductDefault);
    for layer in layers {
        let Some(value) = layer
            .settings
            .agents
            .as_ref()
            .and_then(|agents| agents.get_ref().desktop_session.as_ref())
        else {
            continue;
        };
        resolved = Sourced::new(*value.get_ref(), layer.source_at(value.span()));
    }
    resolved
}

fn agents_sandbox(layers: &[Layer]) -> Sourced<AgentSandbox> {
    let mut resolved = Sourced::new(AgentSandbox::Required, Source::ProductDefault);
    for layer in layers {
        let Some(value) = layer
            .settings
            .agents
            .as_ref()
            .and_then(|agents| agents.get_ref().sandbox.as_ref())
        else {
            continue;
        };
        resolved = Sourced::new(*value.get_ref(), layer.source_at(value.span()));
    }
    resolved
}

fn agents_project_sandbox(
    layers: &[Layer],
) -> Result<BTreeMap<String, Sourced<AgentSandbox>>, ConfigError> {
    let mut resolved = BTreeMap::new();
    for layer in layers {
        let projects = layer
            .settings
            .agents
            .as_ref()
            .and_then(|agents| agents.get_ref().project_sandbox.as_ref());
        for (project, value) in projects.into_iter().flatten() {
            let source = layer.source_at(value.span());
            if !usage::is_project_name(project) {
                return Err(ConfigError::Invalid {
                    key: show::project_sandbox_key(project),
                    source,
                    reason: usage::NOT_A_PROJECT_NAME.to_owned(),
                });
            }
            resolved.insert(project.clone(), Sourced::new(*value.get_ref(), source));
        }
    }
    Ok(resolved)
}

fn agents_confined_runs(layers: &[Layer]) -> Sourced<ConfinedRuns> {
    let mut resolved = Sourced::new(ConfinedRuns::Required, Source::ProductDefault);
    for layer in layers {
        let Some(value) = layer
            .settings
            .agents
            .as_ref()
            .and_then(|agents| agents.get_ref().confined_runs.as_ref())
        else {
            continue;
        };
        resolved = Sourced::new(*value.get_ref(), layer.source_at(value.span()));
    }
    resolved
}

fn tui_attention_bell(layers: &[Layer]) -> Sourced<bool> {
    let mut resolved = Sourced::new(true, Source::ProductDefault);
    for layer in layers {
        let Some(value) = layer
            .settings
            .tui
            .as_ref()
            .and_then(|tui| tui.get_ref().attention_bell.as_ref())
        else {
            continue;
        };
        resolved = Sourced::new(*value.get_ref(), layer.source_at(value.span()));
    }
    resolved
}

/// Product defaults, then each `[[start_files]]` entry: a new label adds a file, an existing
/// label replaces that file in place.
fn start_files(layers: &[Layer], home: &Path) -> Result<Vec<Sourced<StartFile>>, ConfigError> {
    let mut declared: Vec<Sourced<StartFile>> = start_files::DEFAULT_START_FILES
        .iter()
        .map(|(label, relative_path, providers)| {
            Sourced::new(
                StartFile {
                    label: label.to_string(),
                    path: home.join(relative_path),
                    providers: providers.iter().map(|name| name.to_string()).collect(),
                },
                Source::ProductDefault,
            )
        })
        .collect();
    for layer in layers {
        let Some(entries) = &layer.settings.start_files else {
            continue;
        };
        let mut labels_in_layer: Vec<&str> = Vec::new();
        for entry in entries.get_ref() {
            let source = layer.source_at(entry.span());
            let start_file = validate_start_file(entry.get_ref(), home, &source)?;
            if labels_in_layer.contains(&start_file.label.as_str()) {
                return Err(invalid_start_file(&source, "repeats a label in this file"));
            }
            labels_in_layer.push(&entry.get_ref().label);
            let replacement = Sourced::new(start_file, source);
            match declared
                .iter_mut()
                .find(|existing| existing.value.label == replacement.value.label)
            {
                Some(existing) => *existing = replacement,
                None => declared.push(replacement),
            }
        }
    }
    Ok(declared)
}

fn invalid_start_file(source: &Source, reason: &str) -> ConfigError {
    ConfigError::Invalid {
        key: "start_files".to_string(),
        source: source.clone(),
        reason: format!("entry {reason}"),
    }
}

fn validate_start_file(
    entry: &StartFileEntry,
    home: &Path,
    source: &Source,
) -> Result<StartFile, ConfigError> {
    if entry.label.trim().is_empty() {
        return Err(invalid_start_file(source, "has an empty label"));
    }
    // Labels match defaults by equality: "CLAUDE.md " would silently add a second file.
    if entry.label.trim() != entry.label {
        return Err(invalid_start_file(
            source,
            &format!("label {:?} has surrounding whitespace", entry.label),
        ));
    }
    let path = expand_path(&entry.path, home)
        .map_err(|reason| invalid_start_file(source, &format!("path {reason}")))?;
    if entry.providers.is_empty() {
        return Err(invalid_start_file(source, "names no providers"));
    }
    if let Some(unknown) = entry
        .providers
        .iter()
        .find(|provider| !KNOWN_PROVIDERS.contains(&provider.as_str()))
    {
        return Err(invalid_start_file(
            source,
            &format!(
                "names unknown provider {unknown:?}; known: {}",
                KNOWN_PROVIDERS.join(", ")
            ),
        ));
    }
    Ok(StartFile {
        label: entry.label.clone(),
        path,
        providers: entry.providers.clone(),
    })
}

/// The project's `[[checks]]`, in its order. Only the project file declares them, so there
/// is one list and no precedence.
fn checks(layers: &[Layer]) -> Result<Vec<Sourced<Check>>, ConfigError> {
    let mut checks: Vec<Sourced<Check>> = Vec::new();
    for layer in layers {
        let Some(entries) = &layer.settings.checks else {
            continue;
        };
        for entry in entries.get_ref() {
            let source = layer.source_at(entry.span());
            let check = entry.get_ref();
            let invalid = |reason: String| ConfigError::Invalid {
                key: "checks".to_string(),
                source: source.clone(),
                reason: format!("entry {reason}"),
            };
            if check.name.trim().is_empty() {
                return Err(invalid("has an empty name".to_string()));
            }
            if check.command.trim().is_empty() {
                return Err(invalid(format!("{:?} has an empty command", check.name)));
            }
            if let Some(reason) = check
                .working_directory
                .as_deref()
                .and_then(outside_the_checkout)
            {
                return Err(invalid(format!(
                    "{:?} has a working_directory that {reason}",
                    check.name
                )));
            }
            if let Some(environment) = check.environment.as_deref()
                && !ExecutionEnvironment::ALL
                    .iter()
                    .any(|known| known.as_str() == environment)
            {
                return Err(invalid(format!(
                    "{:?} has the environment {environment:?}; it is native, sandbox or docker",
                    check.name
                )));
            }
            let environment = check.environment.as_deref().unwrap_or("sandbox");
            let is_docker = environment == ExecutionEnvironment::Docker.as_str();
            match (&check.image, is_docker) {
                (None, true) => {
                    return Err(invalid(format!(
                        "{:?} runs in docker and names no image",
                        check.name
                    )));
                }
                (Some(_), false) => {
                    return Err(invalid(format!(
                        "{:?} names an image but runs in {environment}; only a docker check \
                         runs in an image",
                        check.name
                    )));
                }
                (Some(image), true) if !is_image_reference(image) => {
                    return Err(invalid(format!(
                        "{:?} names the image {image:?}; an image is ASCII letters, digits \
                         and `._-/:@`, at most {IMAGE_MAX_CHARS} characters, not starting with `-`",
                        check.name
                    )));
                }
                (Some(image), true) if !is_pinned_by_digest(image) => {
                    return Err(invalid(format!(
                        "{:?} names the image {image:?} without its digest; pin it as \
                         `name@sha256:<64 hex digits>` (`docker buildx imagetools inspect \
                         IMAGE` prints it), so a new image is a change to this file",
                        check.name
                    )));
                }
                _ => {}
            }
            if checks.iter().any(|known| known.value.name == check.name) {
                return Err(invalid(format!("repeats the name {:?}", check.name)));
            }
            checks.push(Sourced::new(
                Check {
                    name: check.name.clone(),
                    command: check.command.clone(),
                    working_directory: check
                        .working_directory
                        .clone()
                        .unwrap_or_else(|| ".".to_string()),
                    environment: environment.to_owned(),
                    artifacts: check.artifacts.clone(),
                    image: check.image.clone(),
                },
                source,
            ));
        }
    }
    Ok(checks)
}

/// Only the project file declares the project's own settings, so each has one value and no
/// precedence.
fn execution_environment(layers: &[Layer]) -> Sourced<Option<ExecutionEnvironment>> {
    let mut resolved = Sourced::new(None, Source::ProductDefault);
    for layer in layers {
        let Some(value) = layer
            .settings
            .execution
            .as_ref()
            .and_then(|execution| execution.get_ref().environment.as_ref())
        else {
            continue;
        };
        resolved = Sourced::new(Some(*value.get_ref()), layer.source_at(value.span()));
    }
    resolved
}

fn needs(layers: &[Layer]) -> Result<Sourced<Option<ProjectNeeds>>, ConfigError> {
    let mut resolved = Sourced::new(None, Source::ProductDefault);
    for layer in layers {
        let Some(table) = &layer.settings.needs else {
            continue;
        };
        let source = layer.source_at(table.span());
        let NeedsTable {
            cpu_millis,
            memory_mib,
        } = table.get_ref();
        if cpu_millis.is_none() && memory_mib.is_none() {
            return Err(ConfigError::Invalid {
                key: "needs".to_string(),
                source,
                reason: "names neither cpu_millis nor memory_mib".to_string(),
            });
        }
        let needs = ProjectNeeds {
            cpu_millis: cpu_millis.unwrap_or(0),
            memory_mib: memory_mib.unwrap_or(0),
        };
        resolved = Sourced::new(Some(needs), source);
    }
    Ok(resolved)
}

const IMAGE_MAX_CHARS: usize = 255;

/// A Docker image reference's characters (`registry/name:tag@sha256:...`), never one an
/// engine's command line would read as an option.
fn is_image_reference(image: &str) -> bool {
    !image.is_empty()
        && image.len() <= IMAGE_MAX_CHARS
        && !image.starts_with('-')
        && image
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "._-/:@".contains(character))
}

/// Whether `image` names its content: a name, then `@sha256:` and the 64 lowercase hex
/// digits of its digest.
fn is_pinned_by_digest(image: &str) -> bool {
    let Some((name, digest)) = image.split_once("@sha256:") else {
        return false;
    };
    !name.is_empty()
        && digest.len() == 64
        && digest
            .chars()
            .all(|character| matches!(character, '0'..='9' | 'a'..='f'))
}

/// Each artifact is a path inside the checkout: relative, without `..`.
/// Why `path` would name something outside the checkout, when it would.
fn outside_the_checkout(path: &str) -> Option<&'static str> {
    let path = Path::new(path);
    if path.is_absolute() {
        return Some("is absolute; name it relative to the checkout");
    }
    if path.components().any(|part| part == Component::ParentDir) {
        return Some("contains `..`");
    }
    None
}

fn result_artifacts(layers: &[Layer]) -> Result<Sourced<Vec<String>>, ConfigError> {
    let mut resolved = Sourced::new(Vec::new(), Source::ProductDefault);
    for layer in layers {
        let Some(artifacts) = layer
            .settings
            .results
            .as_ref()
            .and_then(|results| results.get_ref().artifacts.as_ref())
        else {
            continue;
        };
        let source = layer.source_at(artifacts.span());
        for artifact in artifacts.get_ref() {
            let reason = if artifact.trim().is_empty() {
                Some("is empty")
            } else {
                outside_the_checkout(artifact)
            };
            if let Some(reason) = reason {
                return Err(ConfigError::Invalid {
                    key: "results.artifacts".to_string(),
                    source,
                    reason: format!("entry {artifact:?} {reason}"),
                });
            }
        }
        resolved = Sourced::new(artifacts.get_ref().clone(), source);
    }
    Ok(resolved)
}
