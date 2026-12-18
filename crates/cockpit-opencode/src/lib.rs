#![doc = include_str!("../README.md")]

mod sign_in;

mod config_two;
pub mod events;
mod generation;
mod http;
pub mod needs;
mod probe;
mod process;
pub mod server;
pub mod session;

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::Read;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use cockpit_provider_api::{
    Action, Activity, Capabilities, Capability, CommandResult, Conversation, ConversationId,
    Credentials, Delivered, DeliveryTarget, InvalidValue, Key, LaunchCommand, LaunchRequest, Needs,
    Probe, Provenance, Provider, ProviderError, ProviderName, TerminalInput,
};

pub use generation::{Generation, SUPPORTED_VERSIONS};
pub use probe::probe;

pub use server::{Invocation, NativeCommand, Server, ServerError};

/// The OpenCode versions the adapter's conformance tests pass against (`tested-versions.txt`,
/// #732); capabilities are `tested` on each of them.
pub const TESTED_VERSIONS: &str = include_str!("../tested-versions.txt");

/// The OpenCode version the recorded fixtures and the native evidence come from, kept on
/// [`TESTED_VERSIONS`]. Not the version capabilities are tested on: any listed version is.
pub const CONFORMANCE_VERSION: &str = "1.19.5";

/// The OpenCode 2 version its recorded fixtures come from, kept on [`TESTED_VERSIONS`].
pub const CONFORMANCE_VERSION_TWO: &str = "2.2.5";

/// Every flag an OpenCode 1 launch may pass; the conformance test finds each in
/// `opencode --help`.
pub const LAUNCH_FLAGS: [&str; 4] = ["--port", "--hostname", "--session", "--prompt"];

/// Every flag an OpenCode 2 launch may pass to its terminal UI, in `opencode --help`.
pub const TUI_FLAGS_TWO: [&str; 4] = ["--server", "--standalone", "--session", "--prompt"];

/// Every flag an OpenCode 2 launch passes to its server, in `opencode serve --help`.
pub const SERVE_FLAGS_TWO: [&str; 3] = ["--stdio", "--hostname", "--port"];

/// The only address a session's server listens on.
pub const SERVER_HOSTNAME: &str = "127.0.0.1";

/// The user name of the server's basic authentication; OpenCode's default, set explicitly so
/// an inherited `OPENCODE_SERVER_USERNAME` cannot change it.
pub const SERVER_USERNAME: &str = "opencode";

/// The variables a launch sets for OpenCode itself; the conformance test finds each name in
/// the binary. The password protects the session's server from every other local user and
/// program; the inline configuration loads the plugin bridge into this server only.
pub const OPENCODE_VARIABLES: [&str; 3] = [
    "OPENCODE_SERVER_PASSWORD",
    "OPENCODE_SERVER_USERNAME",
    "OPENCODE_CONFIG_CONTENT",
];

/// [`OPENCODE_VARIABLES`] for OpenCode 2, whose server has one fixed user,
/// [`SERVER_USERNAME`].
pub const OPENCODE_VARIABLES_TWO: [&str; 2] = ["OPENCODE_PASSWORD", "OPENCODE_CONFIG_CONTENT"];

/// OpenCode's own compaction threshold, the `compaction.reserved` setting: the room kept free
/// below the model's context window before compaction starts, as a token count (`20000`).
/// The tested 1.19.5 reads this name (its `session/overflow.ts`); `compaction.buffer` is the
/// 2.x configuration's name for it ([`COMPACTION_BUFFER_SETTING`]), which 1.19.5 does not
/// read (#1107). The `"15%"` form came on 2026-10-30 (anomalyco/opencode#60647, after
/// 2.0.0) for `buffer`, and follows the tested version. The dotted name is in the program
/// (its normaliser to the 2.x configuration), so the probe finds a version that has the
/// setting (#783). A launch with a [`LaunchRequest::compaction_threshold`] sets it in
/// `OPENCODE_CONFIG_CONTENT`.
pub const COMPACTION_RESERVED_SETTING: &str = "compaction.reserved";

/// [`COMPACTION_RESERVED_SETTING`] under its OpenCode 2 name.
pub const COMPACTION_BUFFER_SETTING: &str = "compaction.buffer";

/// The variables the plugin reads: the bridge program, the `cockpit` program it reports
/// through, and the port of the server the plugin must run in.
pub const PLUGIN_VARIABLES: [&str; 3] = [
    "TORLEK_OPENCODE_BRIDGE",
    "TORLEK_OPENCODE_COCKPIT",
    "TORLEK_OPENCODE_PORT",
];

/// The name Cockpit's MCP server (`cockpit mcp`) has in every harness a launch registers it
/// with (#419).
pub const MCP_SERVER_NAME: &str = "torlek";

/// The plugin OpenCode 1 loads in every launch with a bridge.
pub const PLUGIN_SOURCE: &str = include_str!("../plugin/cockpit-opencode-plugin.js");

const PLUGIN_FILE: &str = "cockpit-opencode-plugin.js";

/// The files of [`Bridge::plugin_dir`], by name. OpenCode 1 loads [`PLUGIN_SOURCE`] by its
/// file; OpenCode 2 loads the folder through its `index.js`, which runs the same plugin. The
/// daemon writes them; [`Bridge::check`] refuses other content.
pub const PLUGIN_FILES: [(&str, &str); 2] = [
    (PLUGIN_FILE, PLUGIN_SOURCE),
    ("index.js", include_str!("../plugin/index.js")),
];

/// How long `opencode --version` may take at discovery.
const VERSION_DEADLINE: Duration = Duration::from_secs(10);

/// How long the bridge may take to answer [`BRIDGE_VERSION_FLAG`] at the daemon's start.
const BRIDGE_CHECK_DEADLINE: Duration = Duration::from_secs(10);

/// The argument that makes `cockpit-opencode-bridge` print [`bridge_version_line`] and exit.
pub const BRIDGE_VERSION_FLAG: &str = "--version";

/// What `cockpit-opencode-bridge --version` prints: its name and the version it was built as.
pub fn bridge_version_line() -> String {
    format!("torlek-opencode-bridge {}", env!("CARGO_PKG_VERSION"))
}

/// What a launch ships into the sandbox: the folder of the plugin OpenCode loads
/// ([`PLUGIN_FILES`]), the bridge program it runs for each event it forwards, which is also
/// what an OpenCode 2 session runs in its terminal ([`session`]), and the `cockpit` program
/// the bridge reports through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bridge {
    pub plugin_dir: PathBuf,
    pub bridge_program: PathBuf,
    pub cockpit_program: PathBuf,
}

impl Bridge {
    /// Whether this bridge can run here: its files exist, the plugin is this release's
    /// [`PLUGIN_FILES`], `cockpit` has its execute bit, and the bridge runs and answers
    /// [`BRIDGE_VERSION_FLAG`] with this release's [`bridge_version_line`]. The reason when
    /// not. Blocks up to 10 seconds.
    pub fn check(&self) -> Result<(), String> {
        self.check_within(BRIDGE_CHECK_DEADLINE)
    }

    /// [`Bridge::check`], giving up on the bridge after `deadline`.
    pub fn check_within(&self, deadline: Duration) -> Result<(), String> {
        let plugin_files = PLUGIN_FILES.map(|(name, source)| (self.plugin_dir.join(name), source));
        let missing: Vec<String> = plugin_files
            .iter()
            .map(|(file, _)| file)
            .chain([&self.bridge_program, &self.cockpit_program])
            .filter(|file| !file.is_file())
            .map(|file| file.display().to_string())
            .collect();
        if !missing.is_empty() {
            return Err(format!("{} missing", missing.join(" and ")));
        }
        if !self.plugin_dir.is_absolute() {
            return Err(format!(
                "{} is not an absolute path, which OpenCode would resolve from the project",
                self.plugin_dir.display()
            ));
        }
        for (file, source) in &plugin_files {
            let written = std::fs::read_to_string(file)
                .map_err(|error| format!("{}: {error}", file.display()))?;
            if written != *source {
                return Err(format!("{} is not this release's plugin", file.display()));
            }
        }
        if !is_executable(&self.cockpit_program) {
            return Err(format!(
                "{} has no execute bit, so the bridge cannot run it",
                self.cockpit_program.display()
            ));
        }
        let answer =
            process::run_with_deadline(&self.bridge_program, BRIDGE_VERSION_FLAG, deadline)
                .map_err(|reason| format!("{}: {reason}", self.bridge_program.display()))?;
        let expected = bridge_version_line();
        if answer != expected {
            return Err(format!(
                "{}: `{BRIDGE_VERSION_FLAG}` printed {answer:?}, not this release's {expected:?}",
                self.bridge_program.display()
            ));
        }
        Ok(())
    }
}

/// `OPENCODE_CONFIG_CONTENT`: OpenCode merges it over the owner's configuration files. With
/// the bridge, its plugin joins the owner's and `cockpit mcp` is registered as the
/// [`MCP_SERVER_NAME`] MCP server (#419); with `instruction_skills`, that folder joins the
/// owner's `skills.paths`, so OpenCode lists the bundle's `cockpit` skill (#419); with
/// `compaction_threshold`, it is the session's [`COMPACTION_RESERVED_SETTING`], over the one in
/// the owner's `compaction` table (#783); each of `hidden_skills` is denied in `permission.skill`
/// (#787). `owner` is the value the owner already set, which this one replaces: its settings
/// are kept. Refused when it is not a JSON object, a list or table Cockpit joins has another
/// shape, or it already names a [`MCP_SERVER_NAME`] server, rather than dropping the owner's
/// settings unseen. These are OpenCode 1's setting names; [`config_two`] has OpenCode 2's.
fn inline_config(
    generation: Generation,
    owner: Option<&OsStr>,
    bridge: Option<&Bridge>,
    instruction_skills: Option<&Path>,
    hidden_skills: &[String],
    compaction_threshold: Option<&str>,
) -> Result<String, ProviderError> {
    let refused = config_refusal;
    let mut config = match owner {
        None => serde_json::json!({}),
        Some(owner) => {
            let text = owner.to_str().ok_or_else(|| refused("is not UTF-8"))?;
            serde_json::from_str(text).map_err(|_| refused("is not JSON"))?
        }
    };
    let config_object = config
        .as_object_mut()
        .ok_or_else(|| refused("is not a JSON object"))?;
    if generation == Generation::Two {
        let buffer = compaction_threshold.map(compaction_tokens).transpose()?;
        config_two::join(
            config_object,
            bridge,
            instruction_skills,
            hidden_skills,
            buffer,
        )?;
        return Ok(config.to_string());
    }
    if let Some(bridge) = bridge {
        let plugins = config_object
            .entry("plugin")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| refused("has a `plugin` that is not a list"))?;
        plugins.push(bridge.plugin_dir.join(PLUGIN_FILE).to_string_lossy().into());
        let servers = config_object
            .entry("mcp")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| refused("has an `mcp` that is not an object"))?;
        if servers.contains_key(MCP_SERVER_NAME) {
            return Err(refused(&format!(
                "already has an `mcp.{MCP_SERVER_NAME}` server"
            )));
        }
        servers.insert(
            MCP_SERVER_NAME.to_owned(),
            serde_json::json!({
                "type": "local",
                "command": [bridge.cockpit_program.to_string_lossy(), "mcp"],
            }),
        );
    }
    if let Some(folder) = instruction_skills {
        let paths = config_object
            .entry("skills")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| refused("has a `skills` that is not an object"))?
            .entry("paths")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .ok_or_else(|| refused("has a `skills.paths` that is not a list"))?;
        paths.push(folder.to_string_lossy().into());
    }
    if !hidden_skills.is_empty() {
        let denied = config_object
            .entry("permission")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| refused("has a `permission` that is not an object"))?
            .entry("skill")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| refused("has a `permission.skill` that is not an object"))?;
        for name in hidden_skills {
            denied.insert(name.clone(), serde_json::json!("deny"));
        }
    }
    if let Some(threshold) = compaction_threshold {
        let reserved = compaction_tokens(threshold)?;
        config_object
            .entry("compaction")
            .or_insert_with(|| serde_json::json!({}))
            .as_object_mut()
            .ok_or_else(|| refused("has a `compaction` that is not an object"))?
            .insert("reserved".to_owned(), reserved);
    }
    Ok(config.to_string())
}

fn config_refusal(why: &str) -> ProviderError {
    ProviderError {
        reason: format!("OPENCODE_CONFIG_CONTENT {why}, so Torlek's settings cannot join it"),
    }
}

/// `threshold` as the JSON value of [`COMPACTION_RESERVED_SETTING`], in OpenCode's own words: a
/// token count as a number (`20000`), the form every version with the setting takes. Anything
/// else is refused before the launch, since OpenCode would refuse its whole configuration.
fn compaction_tokens(threshold: &str) -> Result<serde_json::Value, ProviderError> {
    let refused = || ProviderError {
        reason: format!(
            "compaction threshold {threshold:?} is not an OpenCode `{COMPACTION_RESERVED_SETTING}`: \
             a token count above zero"
        ),
    };
    let is_plain_count = !threshold.is_empty()
        && !threshold.starts_with('0')
        && threshold.bytes().all(|byte| byte.is_ascii_digit());
    let tokens = is_plain_count
        .then(|| threshold.parse::<u64>().ok())
        .flatten();
    tokens.map(serde_json::Value::from).ok_or_else(refused)
}

fn is_executable(program: &Path) -> bool {
    std::fs::metadata(program).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
}

/// The OpenCode adapter.
#[derive(Debug)]
pub struct OpenCode {
    name: ProviderName,
    program: PathBuf,
    version: Option<String>,
    /// Without it, launches load no plugin and `events` is not reported.
    bridge: Option<Bridge>,
    /// The instruction bundle's folder, added to OpenCode's skill paths (#419).
    instruction_skills: Option<PathBuf>,
    /// The skills of that folder only the user invokes, denied to the model (#787).
    hidden_skills: Vec<String>,
    /// What the runtime probe found in this version, when it ran (#732).
    probe: Option<Probe>,
}

impl OpenCode {
    /// The adapter for `program`, running `version` when known.
    pub fn new(program: PathBuf, version: Option<String>, bridge: Option<Bridge>) -> OpenCode {
        OpenCode {
            name: ProviderName::new("opencode").expect("`opencode` is a valid provider name"),
            program,
            version,
            bridge,
            instruction_skills: None,
            hidden_skills: Vec::new(),
            probe: None,
        }
    }

    /// The program behind any links, since a sandbox binds the file and not the link.
    fn installed_program(&self) -> PathBuf {
        self.program
            .canonicalize()
            .unwrap_or_else(|_| self.program.clone())
    }

    fn generation(&self) -> Generation {
        Generation::of(self.version.as_deref())
    }

    /// What [`probe()`](fn@probe) found in the running version. On a tested version, or for another
    /// version than the one running, the probe changes nothing.
    pub fn with_probe(mut self, probe: Probe) -> OpenCode {
        self.probe = Some(probe);
        self
    }

    /// Every launch with the bridge adds `folder`, the instruction bundle, to OpenCode's
    /// `skills.paths`.
    pub fn with_instruction_skills(mut self, folder: PathBuf) -> OpenCode {
        self.instruction_skills = Some(folder);
        self
    }

    /// Every launch with the bridge denies the model these skills of the folders it lists
    /// (#787). OpenCode lists every skill it finds and reads no `disable-model-invocation`
    /// (`Skill.fmt`, v1.19.5), but a denied one is left out of the system prompt
    /// (`Skill.available`) and the `skill` tool asks permission before loading it, while the
    /// user's `/name` command still loads it (`Command` reads `Skill.all`). Give only names
    /// this release delivered: a skill of the owner's with the same name would be hidden too.
    ///
    /// An inline owner value that sets `permission` or `permission.skill` to one action is
    /// refused; an owner's configuration file that does so (`"ask"`) has it replaced by this
    /// table when OpenCode merges the inline configuration over it, and Cockpit cannot see it.
    pub fn with_hidden_skills(mut self, names: Vec<String>) -> OpenCode {
        self.hidden_skills = names;
        self
    }

    /// The `OPENCODE_CONFIG_CONTENT` a launch sets over `owner`'s: the bridge's plugin and
    /// MCP server, the instruction skills and the skills hidden from the model, each when
    /// this adapter has it, and the session's `compaction_threshold` when one was chosen.
    pub fn inline_config(
        &self,
        owner: Option<&OsStr>,
        compaction_threshold: Option<&str>,
    ) -> Result<String, ProviderError> {
        inline_config(
            self.generation(),
            owner,
            self.bridge.as_ref(),
            self.instruction_skills.as_deref(),
            &self.hidden_skills,
            compaction_threshold,
        )
    }

    /// The adapter for `program`, with the version it prints; refused, naming the version,
    /// when it is not one of [`SUPPORTED_VERSIONS`]. Blocks up to 10 seconds.
    pub fn discover(program: &Path, bridge: Option<Bridge>) -> Result<OpenCode, DiscoveryError> {
        OpenCode::discover_within(program, bridge, VERSION_DEADLINE)
    }

    /// [`OpenCode::discover`], giving up on `--version` after `deadline`.
    pub fn discover_within(
        program: &Path,
        bridge: Option<Bridge>,
        deadline: Duration,
    ) -> Result<OpenCode, DiscoveryError> {
        let failed = |reason: String| DiscoveryError {
            program: program.to_path_buf(),
            reason,
        };
        let output = process::run_with_deadline(program, "--version", deadline).map_err(failed)?;
        // `1.19.5`, `v1.19.5` or, from OpenCode 2, `opencode v2.1.4` (#623).
        let version = match output.split_whitespace().collect::<Vec<_>>()[..] {
            [name, word, ..] if name.eq_ignore_ascii_case("opencode") => {
                Some(word.strip_prefix('v').unwrap_or(word))
            }
            [word, ..] => Some(word.strip_prefix('v').unwrap_or(word)),
            [] => None,
        }
        .filter(|word| is_dotted_version(word))
        .ok_or_else(|| failed(format!("`--version` printed {output:?}, not a version")))?;
        if !generation::is_supported(version) {
            return Err(failed(format!(
                "OpenCode {version} is not supported; Torlek supports {SUPPORTED_VERSIONS}"
            )));
        }
        Ok(OpenCode::new(
            program.to_path_buf(),
            Some(version.to_owned()),
            bridge,
        ))
    }

    /// The first executable `opencode` in the directories of `path` (a `PATH` value).
    pub fn find_on_path(path: &OsStr) -> Option<PathBuf> {
        std::env::split_paths(path)
            .map(|dir| dir.join("opencode"))
            .find(|candidate| {
                candidate
                    .metadata()
                    .is_ok_and(|metadata| metadata.is_file() && is_executable(candidate))
            })
    }

    /// `tested` on a version in [`TESTED_VERSIONS`]; on any other, `probed` when the probe
    /// found every requirement, `discovered` without a clean probe.
    pub fn provenance(&self) -> Provenance {
        Provenance::for_adapter(
            self.version.as_deref(),
            TESTED_VERSIONS,
            self.probe.as_ref(),
        )
    }
}

impl Provider for OpenCode {
    fn name(&self) -> &ProviderName {
        &self.name
    }

    /// None: OpenCode 2 keeps its sign-ins in its database beside its sessions (its
    /// `import_legacy_credentials` migration), so no file holds only a login (#59).
    fn login(&self) -> Result<Option<cockpit_provider_api::Login>, InvalidValue> {
        Ok(None)
    }

    fn sign_in(&self) -> cockpit_provider_api::SignIn {
        self.sign_in_within(Duration::from_secs(10))
    }

    fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    fn capabilities(&self) -> Capabilities {
        // Events and outcomes reach Cockpit only through the plugin bridge, and without
        // them the activity is never known, so `input` would refuse every submit and cancel.
        let bridged = self.bridge.is_some().then_some([
            Capability::Submit,
            Capability::Cancel,
            Capability::Events,
            Capability::Outcome,
            Capability::Commands,
        ]);
        Capabilities::from_probe(
            self.version.as_deref(),
            TESTED_VERSIONS,
            self.probe.as_ref(),
            [Capability::Resume, Capability::CompactionThreshold]
                .into_iter()
                .chain(bridged.into_iter().flatten()),
        )
    }

    fn probe(&self) -> Option<&Probe> {
        self.probe.as_ref()
    }

    fn needs(&self) -> Result<Needs, InvalidValue> {
        match self.generation() {
            Generation::One => needs::needs(),
            Generation::Two => needs::needs_with(&self.installed_program()),
        }
    }

    fn credentials(&self) -> Result<Credentials, InvalidValue> {
        needs::credentials()
    }

    fn launch(&self, request: &LaunchRequest<'_>) -> Result<LaunchCommand, ProviderError> {
        request.require(&self.capabilities())?;
        let port = free_loopback_port()?;
        let server_words: [OsString; 4] = [
            "--port".into(),
            port.to_string().into(),
            "--hostname".into(),
            SERVER_HOSTNAME.into(),
        ];
        let (program, mut arguments, mut environment) = match (self.generation(), &self.bridge) {
            (Generation::One, _) => (
                self.program.clone(),
                server_words.to_vec(),
                vec![
                    ("OPENCODE_SERVER_PASSWORD".into(), new_password()?.into()),
                    ("OPENCODE_SERVER_USERNAME".into(), SERVER_USERNAME.into()),
                ],
            ),
            (Generation::Two, Some(bridge)) => (
                bridge.bridge_program.clone(),
                session::arguments(&self.installed_program(), request.session_dir, server_words),
                vec![("OPENCODE_PASSWORD".into(), new_password()?.into())],
            ),
            // OpenCode 2's own private server, on a port and password only it knows: without
            // the bridge nothing here talks to it. Without the flag it would join the
            // background service every other OpenCode shares.
            (Generation::Two, None) => (
                self.program.clone(),
                vec!["--standalone".into()],
                Vec::new(),
            ),
        };
        // OpenCode names a new session only when its first prompt is submitted, so the
        // bridge's first report names it (cockpit-sessions follows it).
        let conversation = match request.conversation {
            Conversation::New => None,
            Conversation::Resume(id) => {
                let id = server::session_id(id)?;
                arguments.extend(["--session".into(), id.as_str().into()]);
                Some(id)
            }
        };
        // One word, so a message starting with `-` is never read as a flag.
        if let Some(message) = request.first_message {
            let mut prompt = OsString::from("--prompt=");
            prompt.push(message);
            arguments.push(prompt);
        }
        // Only with the bridge, like `cockpit mcp` (#419), or a chosen compaction threshold
        // (#783): a launch with neither leaves the owner's inline configuration as it is, so a
        // shape Cockpit cannot join never stops it.
        if self.bridge.is_some() || request.compaction_threshold.is_some() {
            let owner = std::env::var_os("OPENCODE_CONFIG_CONTENT");
            environment.push((
                "OPENCODE_CONFIG_CONTENT".into(),
                self.inline_config(owner.as_deref(), request.compaction_threshold)?
                    .into(),
            ));
        }
        if let Some(bridge) = &self.bridge {
            let [bridge_variable, cockpit_variable, port_variable] = PLUGIN_VARIABLES;
            environment.extend([
                (bridge_variable.into(), bridge.bridge_program.clone().into()),
                (
                    cockpit_variable.into(),
                    bridge.cockpit_program.clone().into(),
                ),
                (port_variable.into(), port.to_string().into()),
            ]);
        }
        Ok(LaunchCommand {
            program,
            arguments,
            environment,
            conversation,
        })
    }

    fn input(
        &self,
        action: &Action<'_>,
        activity: Option<Activity>,
    ) -> Result<Vec<TerminalInput>, ProviderError> {
        self.capabilities().require(action.capability())?;
        let refused = |reason: &str| ProviderError {
            reason: reason.to_owned(),
        };
        match action {
            // The TUI aborts the turn on the second Escape within 5 seconds; while it waits,
            // Escape would close whatever is open instead.
            Action::Cancel => match activity {
                Some(Activity::Working) => Ok(vec![
                    TerminalInput::Key(Key::Escape),
                    TerminalInput::Key(Key::Escape),
                ]),
                _ => Err(refused("cancel runs only during a turn")),
            },
            Action::Compact => Err(ProviderError::unsupported(Capability::Compact)),
            Action::Submit(message) => {
                typed_message_refusal(message).map_or(Ok(()), |reason| Err(refused(reason)))?;
                match activity {
                    // The TUI submits during a turn too; OpenCode queues the message.
                    Some(Activity::Waiting | Activity::Working) => Ok(vec![
                        TerminalInput::Text((*message).to_owned()),
                        TerminalInput::Key(Key::Enter),
                    ]),
                    Some(Activity::NeedsYou) => {
                        Err(refused("a dialog is open in its terminal; answer it first"))
                    }
                    None => Err(refused(
                        "its activity is unknown, so a message could answer a dialog",
                    )),
                }
            }
        }
    }

    fn deliver(
        &self,
        action: &Action<'_>,
        target: &DeliveryTarget<'_>,
        conversation: &ConversationId,
    ) -> Result<Delivered, ProviderError> {
        self.capabilities().require(action.capability())?;
        let server = launch_server(target)?;
        match action {
            Action::Submit(message) => {
                server.deliver(conversation, message, None)?;
                Ok(Delivered::Accepted)
            }
            Action::Cancel => {
                server.abort(conversation)?;
                Ok(Delivered::Interrupted)
            }
            Action::Compact => Err(ProviderError::unsupported(Capability::Compact)),
        }
    }

    fn commands(&self, target: &DeliveryTarget<'_>) -> Result<Vec<NativeCommand>, ProviderError> {
        self.capabilities().require(Capability::Commands)?;
        Ok(launch_server(target)?.commands()?)
    }

    fn invoke_command(
        &self,
        target: &DeliveryTarget<'_>,
        conversation: &ConversationId,
        command: &str,
        arguments: &str,
    ) -> Result<CommandResult, ProviderError> {
        self.capabilities().require(Capability::Commands)?;
        Ok(launch_server(target)?.invoke_command(
            conversation,
            command,
            arguments,
            None,
            server::REQUEST_DEADLINE,
        )?)
    }
}

fn launch_server(target: &DeliveryTarget<'_>) -> Result<Server, ProviderError> {
    target.launch.and_then(Server::from_launch).ok_or_else(|| ProviderError {
        reason: "OpenCode delivery needs its host-retained launch with the server's port and password".to_owned(),
    })
}

/// Why typing `message` into the TUI's prompt would not submit it as written, if it would
/// not. A leading `/` or `!` and any `@` open a menu that Enter would pick from; `exit`,
/// `quit` and `:q` quit OpenCode. [`Server::deliver`] sends any text as written.
fn typed_message_refusal(message: &str) -> Option<&'static str> {
    let trimmed = message.trim();
    if trimmed.is_empty() || message.chars().any(char::is_control) {
        return Some("a message is one line of text");
    }
    if trimmed.starts_with(['/', '!']) || message.contains('@') {
        return Some("a typed message starting with `/` or `!`, or holding `@`, opens a menu");
    }
    if ["exit", "quit", ":q"].contains(&trimmed) {
        return Some("typing that message quits OpenCode");
    }
    None
}

/// OpenCode's program could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryError {
    pub program: PathBuf,
    pub reason: String,
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.program.display(), self.reason)
    }
}

impl std::error::Error for DiscoveryError {}

fn is_dotted_version(word: &str) -> bool {
    let parts: Vec<&str> = word.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// A loopback port free right now. Another program may take it before OpenCode listens;
/// OpenCode then fails to start, which the session shows, rather than share a server.
fn free_loopback_port() -> Result<u16, ProviderError> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|error| ProviderError {
            reason: format!("cannot find a free loopback port for its server: {error}"),
        })
}

/// 128 random bits as hex: the session server's password.
fn new_password() -> Result<String, ProviderError> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|error| ProviderError {
            reason: format!("cannot read /dev/urandom for its server's password: {error}"),
        })?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}
