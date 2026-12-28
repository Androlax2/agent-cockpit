//! Serves `readiness` (#50): gathers each fact from its owner (the tmux and platform the
//! start found, the providers it wired, resource admission, the workflow presets, the
//! project registry and the configuration), lets `cockpit-readiness` assess them, and converts
//! the report to the wire. The statuses and next actions live in that crate; this file maps.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cockpit_protocol::{ErrorCode, Outcome, ReadinessStatusView, Reply, RequirementView};
use cockpit_readiness::{
    CheckoutFacts, ControlFacts, HostFacts, PresetFacts, ProjectFacts, ProjectNeeds, ProviderFacts,
    ProviderFound, PushFacts, Report, SignInFacts, Status, Trust,
};
use cockpit_resource_admission::{Availability, Backend, ControlSupport};

use crate::routes::{Route, WorkClass, refusal};

/// What the readiness report is gathered from.
#[derive(Clone)]
pub(crate) struct Context {
    pub(crate) database: Arc<cockpit_turso::Database>,
    pub(crate) sessions: Arc<cockpit_sessions::Sessions>,
    pub(crate) admission: Arc<Backend>,
    /// The sandbox launches go through, with the platform the start detected.
    pub(crate) sandbox: cockpit_sandbox::Sandbox,
    /// The tmux version the start found, or why it refused it.
    pub(crate) tmux: Result<String, String>,
    /// Every provider the start tried, wired or not.
    pub(crate) providers: Vec<ProviderFacts>,
    pub(crate) sign_in_providers: Vec<Arc<dyn cockpit_provider_api::Provider>>,
    /// Read on each request, so a changed configuration shows at once.
    pub(crate) environment: cockpit_config::Environment,
    /// Copy out of the viewer and CMD+V's image paste into it (#848).
    pub(crate) manager: Arc<crate::manager::Manager>,
    /// Held while status commands run on after the report that started them left (#1048).
    /// They are then outside that report's bulk lane place, so only one report's may be: a
    /// report that finds this taken waits for its own.
    pub(crate) early_answer: Arc<tokio::sync::Semaphore>,
    /// The owner and the folder a project's engine is checked and set up with (#390).
    pub(crate) containers: crate::containers::Host,
    /// Whether approved runs are confined, and the supervisor that starts them (#1387).
    pub(crate) run_settings: Arc<cockpit_approvals::RunSettings>,
    pub(crate) processes: cockpit_processes::Supervisor,
    /// What a read of a project's forge goes through: its origin and the adapters (#695).
    pub(crate) git: cockpit_projects::Git,
    pub(crate) forge_adapters: Arc<crate::forges::Adapters>,
    /// The gitleaks agent pushes are scanned with (#694): the `push` line reports it.
    pub(crate) secret_scanner: cockpit_projects::SecretScanner,
}

impl Context {
    pub(crate) fn early_answer() -> Arc<tokio::sync::Semaphore> {
        Arc::new(tokio::sync::Semaphore::new(1))
    }
}

/// The facts a wired provider reports about itself.
pub(crate) fn provider_found(provider: &dyn cockpit_provider_api::Provider) -> ProviderFacts {
    let capabilities = provider.capabilities();
    let reported: Vec<_> = cockpit_provider_api::Capability::ALL
        .into_iter()
        .filter_map(|capability| Some((capability, capabilities.provenance(capability)?)))
        .collect();
    let tested = !reported.is_empty()
        && reported.iter().all(|(_, provenance)| {
            matches!(provenance, cockpit_provider_api::Provenance::Tested { .. })
        });
    let probe = provider.probe().map(|probe| cockpit_readiness::ProbeFacts {
        is_clean: probe.is_clean(),
        summary: probe.summary(),
    });
    ProviderFacts {
        name: provider.name().as_str().to_owned(),
        found: Ok(ProviderFound {
            version: provider.version().map(str::to_owned),
            tested,
            probe,
            capabilities: reported
                .into_iter()
                .map(|(capability, _)| capability.as_str().to_owned())
                .collect(),
            // Startup diagnostics do not probe authentication. Readiness refreshes it
            // on its bulk worker for every request, so a login needs no daemon restart. A
            // provider keeps this fact in a report that left before its answer (#1048).
            sign_in: sign_in_fact(cockpit_provider_api::SignIn::unknown(
                "sign-in has not been probed",
                "run `torlek doctor`",
            )),
            // Read with each report, under the setting the daemon applies then.
            sandbox_credentials: Vec::new(),
        }),
    }
}

/// Sign-in and Docker are probed in the request, so the work runs in the bulk lane.
pub(crate) fn route(
    project: Option<String>,
    is_one_sign_in_enough: bool,
    context: Context,
) -> Route {
    let project = match project.map(PathBuf::from) {
        Some(dir) if !dir.is_absolute() => {
            return Route::Answer(refusal(
                ErrorCode::InvalidArgument,
                &format!("{} is not an absolute directory", dir.display()),
            ));
        }
        other => other,
    };
    Route::Run {
        class: WorkClass::Bulk,
        job: Box::pin(async move {
            let project = match project {
                Some(dir) => match tokio::task::spawn_blocking(move || {
                    dir.canonicalize()
                        .map_err(|error| format!("{}: {error}", dir.display()))
                })
                .await
                {
                    Ok(Ok(dir)) => Some(dir),
                    Ok(Err(problem)) => return refusal(ErrorCode::InvalidArgument, &problem),
                    Err(error) => return refusal(ErrorCode::Internal, &error.to_string()),
                },
                None => None,
            };
            match requirements(project, is_one_sign_in_enough, context).await {
                Ok(requirements) => Outcome::Ok(Reply::Readiness { requirements }),
                Err(error) => {
                    tracing::error!(%error, "the readiness report failed");
                    refusal(
                        ErrorCode::Internal,
                        &format!("the readiness report failed: {error}"),
                    )
                }
            }
        }),
    }
}

/// The readiness report as `torlek doctor` shows it; also the support bundle's section.
/// `is_one_sign_in_enough` is the request's (#1048): `torlek` alone sets it.
pub(crate) async fn requirements(
    project: Option<PathBuf>,
    is_one_sign_in_enough: bool,
    context: Context,
) -> Result<Vec<RequirementView>, String> {
    let report = report(project, is_one_sign_in_enough, context).await?;
    Ok(report
        .requirements
        .into_iter()
        .map(requirement_view)
        .collect())
}

async fn report(
    project: Option<PathBuf>,
    is_one_sign_in_enough: bool,
    context: Context,
) -> Result<Report, String> {
    let clipboard = {
        let context = context.clone();
        tokio::task::spawn_blocking(move || clipboard_requirements(&context))
            .await
            .map_err(|error| error.to_string())?
    };
    let daemon_lines: Vec<cockpit_readiness::Requirement> = clipboard
        .into_iter()
        .chain([
            confined_runs_requirement(&context).await,
            crate::root_route::requirement(&context).await,
        ])
        .collect();
    let mut host = host_facts(&context).await?;
    // Each provider's status command takes its own time (opencode's most of a second), so
    // they are asked together and the report waits for the slowest, not for their sum (#1048).
    let mut sign_ins = tokio::task::JoinSet::new();
    for provider in context.sign_in_providers.clone() {
        sign_ins.spawn_blocking(move || (provider.name().as_str().to_owned(), provider.sign_in()));
    }
    let mut early_answer = if is_one_sign_in_enough {
        Arc::clone(&context.early_answer).try_acquire_owned().ok()
    } else {
        None
    };
    while let Some(answer) = sign_ins.join_next().await {
        let (name, sign_in) = answer.map_err(|error| error.to_string())?;
        let is_signed_in = matches!(sign_in.status, cockpit_provider_api::SignInStatus::SignedIn);
        if let Some(found) = host
            .providers
            .iter_mut()
            .find(|fact| fact.name == name)
            .and_then(|fact| fact.found.as_mut().ok())
        {
            found.sign_in = sign_in_fact(sign_in);
        }
        if is_signed_in && let Some(early_answer) = early_answer.take() {
            // Each status command still running ends within its own deadline.
            tokio::spawn(async move {
                while sign_ins.join_next().await.is_some() {}
                drop(early_answer);
            });
            break;
        }
    }
    let (dir, checkout) = match &project {
        Some(dir) => {
            let (dir, checkout) = checkout_of(dir, &context.database).await?;
            (Some(dir), checkout)
        }
        None => (None, None),
    };
    let owner = context.sessions.owner_settings();
    // A sandboxed sign-in matters to the project's sandboxed sessions, or to any project's.
    let has_sandboxed_sessions = match &checkout {
        Some(checkout) => {
            owner.sandbox_of(checkout.project.as_str()) == cockpit_config::AgentSandbox::Required
        }
        None => std::iter::once(&owner.sandbox)
            .chain(owner.project_sandbox.values())
            .any(|mode| *mode == cockpit_config::AgentSandbox::Required),
    };
    // A session kept sandboxed signs in at its next launch as the project's others did (#1520).
    let kept_sandboxed: Vec<_> = context
        .sessions
        .kept_sessions()
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|kept| {
            kept.recorded == cockpit_config::AgentSandbox::Required
                && checkout
                    .as_ref()
                    .is_none_or(|checkout| checkout.project.as_str() == kept.project)
        })
        .collect();
    for fact in &mut host.providers {
        let is_sandboxed =
            has_sandboxed_sessions || kept_sandboxed.iter().any(|kept| kept.provider == fact.name);
        if is_sandboxed && let Ok(found) = fact.found.as_mut() {
            // A failure that is not the credential file's is no row about the file.
            found.sandbox_credentials = context
                .sessions
                .sandbox_credential_state(&fact.name)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(provider = %fact.name, %error, "the sandboxed sign-in is not checked");
                    Vec::new()
                });
        }
    }
    let environment = context.environment.clone();
    let config_dir = dir.clone();
    let config = tokio::task::spawn_blocking(move || {
        cockpit_config::load(&environment, config_dir.as_deref(), &[])
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?;
    // Read beside the file it is compared with (#963): a `config reload` during the sign-in
    // probes above would otherwise leave the older setting against the newer file.
    let owner = context.sessions.owner_settings();
    host.sandbox_setting = owner.sandbox;
    host.project_sandbox = owner.project_sandbox.clone();
    let Some(dir) = dir else {
        return Ok(with_daemon_lines(
            cockpit_readiness::assess(&host, &config, None),
            &context,
            daemon_lines,
        ));
    };
    let checkout = match (&config, checkout) {
        (Ok(config), Some(checkout)) => Some(checkout_facts(config, checkout)),
        _ => None,
    };
    let needs_docker = matches!(&config, Ok(config) if cockpit_readiness::needs_docker(config));
    // Sandboxed sessions never reach the owner's engine (#856's table): under `required` the
    // project's own engine is the one that counts, and an unregistered directory has none.
    let setting = match &checkout {
        Some(checkout) => owner.sandbox_of(&checkout.project),
        None => owner.sandbox,
    };
    let is_sandboxed = setting == cockpit_config::AgentSandbox::Required;
    let docker = if needs_docker && !is_sandboxed {
        Some(
            tokio::task::spawn_blocking(probe_docker)
                .await
                .map_err(|error| error.to_string())?,
        )
    } else {
        None
    };
    let engine = match &checkout {
        Some(checkout) if needs_docker && is_sandboxed => Some(
            crate::containers::project_engine(
                &context.database,
                &context.containers,
                &checkout.project,
            )
            .await,
        ),
        _ => None,
    };
    // An unregistered directory has no launch to read; the `project` line says so.
    let launch = match &checkout {
        Some(_) => Some(launches(&context, &dir).await),
        None => None,
    };
    let push = match &checkout {
        Some(checkout) => Some(
            push_facts(
                &context.database,
                &context.secret_scanner,
                &checkout.project,
            )
            .await,
        ),
        None => None,
    };
    // An unregistered directory has no forge Torlek reads; the `project` line says so.
    let protection = match &checkout {
        Some(checkout) => Some(
            crate::protection::requirement(
                crate::protection::Context {
                    database: Arc::clone(&context.database),
                    git: context.git.clone(),
                    environment: context.environment.clone(),
                    adapters: Arc::clone(&context.forge_adapters),
                },
                checkout.project.clone(),
                &checkout.project_root,
            )
            .await,
        ),
        None => None,
    };
    // Only sandboxed sessions launch with a compose project name and port block (#1371).
    let compose = if is_sandboxed {
        let reading = dir.clone();
        tokio::task::spawn_blocking(move || compose_files(&reading))
            .await
            .map_err(|error| error.to_string())?
    } else {
        Vec::new()
    };
    let capacity = context.admission.capacity();
    let project = ProjectFacts {
        dir,
        checkout,
        presets: presets(),
        capacity: ProjectNeeds {
            cpu_millis: capacity.cpu_millis,
            memory_mib: capacity.memory_mib,
        },
        docker,
        engine,
        launch,
        compose,
        push,
    };
    let mut report = cockpit_readiness::assess(&host, &config, Some(&project));
    report.requirements.extend(protection);
    Ok(with_daemon_lines(report, &context, daemon_lines))
}

/// The largest compose file readiness reads.
const MAX_COMPOSE_BYTES: u64 = 1024 * 1024;

/// Each of [`cockpit_readiness::COMPOSE_FILES`] in `dir`. An agent writes the checkout, so a
/// file is read only as a plain file of its own, never through a symbolic link. Blocks.
pub(crate) fn compose_files(dir: &Path) -> Vec<cockpit_readiness::ComposeFile> {
    cockpit_readiness::COMPOSE_FILES
        .iter()
        .filter_map(|name| {
            let text =
                cockpit_projects::read_checkout_file(dir, name, MAX_COMPOSE_BYTES).transpose()?;
            Some(cockpit_readiness::ComposeFile {
                name: (*name).to_owned(),
                text,
            })
        })
        .collect()
}

/// `report` with what only the daemon knows: the disk guard's reading and `lines`, the
/// clipboard's, the confined runs' and the root route's.
fn with_daemon_lines(
    mut report: Report,
    context: &Context,
    lines: Vec<cockpit_readiness::Requirement>,
) -> Report {
    report
        .requirements
        .extend(disk_requirement(&context.admission));
    report.requirements.extend(lines);
    report
}

/// Whether approved runs are confined (#1387). Required on a host that cannot confine them
/// blocks: every approved run is refused there, never run unconfined.
async fn confined_runs_requirement(context: &Context) -> cockpit_readiness::Requirement {
    const NAME: &str = "confined runs";
    if context.run_settings.confinement == cockpit_approvals::RunConfinement::Off {
        return cockpit_readiness::Requirement::available(
            NAME,
            "OFF: approved runs have your rights, unconfined (`agents.confined_runs = \"off\"`)",
        )
        .with_advice(
            "to confine them, remove `agents.confined_runs` from your configuration, then \
             restart the daemon",
        );
    }
    match context.processes.confinement_unavailable().await {
        None => cockpit_readiness::Requirement::available(
            NAME,
            "each approved run starts in a systemd user service of its own: it writes only \
             its checkout and the folders its card names, reaches only the hosts its card \
             names, cannot see your keys or Torlek's state, and has no sudo, which needs the \
             root route confined runs do not have yet",
        ),
        Some(reason) => cockpit_readiness::Requirement::needs(
            NAME,
            Status::MissingPrerequisite,
            format!("every approved run is refused: {reason}"),
            "run the daemon under your systemd user manager (a login session, or `loginctl \
             enable-linger`), then restart it; or set `agents.confined_runs = \"off\"` to run \
             approved commands with your rights",
        ),
    }
}

/// Copy out of a session and image paste into it (#848): optional, so neither blocks. Runs
/// tmux.
fn clipboard_requirements(context: &Context) -> [cockpit_readiness::Requirement; 2] {
    let restart = "then restart the daemon";
    let copies_out = match context.manager.passes_copies_out() {
        Ok(true) => cockpit_readiness::Requirement::available(
            "clipboard out",
            "a copy in the session in the viewer (copy mode: the prefix twice, then [) reaches \
             your terminal with OSC 52, when it accepts that, as kitty does",
        ),
        Ok(false) => cockpit_readiness::Requirement::available(
            "clipboard out",
            "not usable, optional: this tmux has no get-clipboard option, so copies stop at \
             the viewer rather than let panes read the clipboard",
        )
        .with_advice(format!(
            "to use it, install a tmux with get-clipboard (3.8 has it), {restart}"
        )),
        Err(reason) => cockpit_readiness::Requirement::available(
            "clipboard out",
            format!("not usable, optional: {reason}"),
        )
        .with_advice("to use it, make tmux available as its own line says"),
    };
    [copies_out, image_paste_requirement(context)]
}

fn image_paste_requirement(context: &Context) -> cockpit_readiness::Requirement {
    let name = "clipboard in";
    let reader = context.manager.clipboard_reader();
    let Some(found) = crate::clipboard::find_program(reader) else {
        return cockpit_readiness::Requirement::available(
            name,
            format!(
                "not usable, optional: no `{}` on the daemon's PATH",
                reader.display()
            ),
        )
        .with_advice(
            "to use it, install wl-clipboard on the daemon's PATH, then restart the daemon",
        );
    };
    let desktop = context.sessions.desktop_environment();
    let Some(display) = crate::clipboard::wayland_display(&desktop) else {
        return cockpit_readiness::Requirement::available(
            name,
            "not usable, optional: no Wayland display imported, so CMD+V in the viewer fails \
             instead of pasting",
        )
        .with_advice(
            "to use it, run `torlek desktop-session import` in a terminal of your desktop; \
             `torlek daemon install` makes your desktop session run it at each login",
        );
    };
    cockpit_readiness::Requirement::available(
        name,
        format!(
            "CMD+V in the viewer pastes the clipboard's PNG into the session on screen ({} on \
             Wayland display {})",
            found.display(),
            display.to_string_lossy()
        ),
    )
}

/// The low-disk guard's last reading (#406); nothing before its first reading or when the
/// owner turned it off.
fn disk_requirement(backend: &Backend) -> Option<cockpit_readiness::Requirement> {
    let space = backend.disk_space()?;
    let detail = format!("{} MiB free, floor {} MiB", space.free_mib, space.floor_mib);
    if !space.is_low() {
        return Some(cockpit_readiness::Requirement::available("disk", detail));
    }
    Some(cockpit_readiness::Requirement::needs(
        "disk",
        cockpit_readiness::Status::MissingPrerequisite,
        format!("{detail}: new launches and heavy jobs wait"),
        "free space, or review what `torlek storage` could prune; waiting work resumes by itself",
    ))
}

fn sign_in_fact(fact: cockpit_provider_api::SignIn) -> SignInFacts {
    use cockpit_provider_api::{Provenance, SignInStatus};
    let provenance = match fact.provenance {
        Provenance::Tested { version } => format!("tested on {version}"),
        Provenance::Probed { .. } | Provenance::Discovered => "unverified".to_owned(),
    };
    let (signed_in, detail, next) = match fact.status {
        SignInStatus::SignedIn => (Some(true), "signed in".to_owned(), String::new()),
        SignInStatus::NotSignedIn { next } => (Some(false), "not signed in".to_owned(), next),
        SignInStatus::Unknown { reason, next } => (None, reason, next),
    };
    SignInFacts {
        signed_in,
        detail: format!("{detail} ({provenance})"),
        next,
    }
}

async fn host_facts(context: &Context) -> Result<HostFacts, String> {
    let read = context
        .database
        .read()
        .await
        .map_err(|error| error.to_string())?;
    let registered_projects = cockpit_projects::projects(&read)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|project| project.name.to_string())
        .collect();
    drop(read);
    let mut kept_unsandboxed: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for kept in context
        .sessions
        .kept_sessions()
        .await
        .map_err(|error| error.to_string())?
    {
        if kept.recorded == cockpit_config::AgentSandbox::Off {
            kept_unsandboxed
                .entry(kept.project)
                .or_default()
                .push(kept.id.to_string());
        }
    }
    let owner = context.sessions.owner_settings();
    Ok(HostFacts {
        platform: platform(context.sandbox.platform()),
        tmux: context.tmux.clone(),
        sandbox_setting: owner.sandbox,
        project_sandbox: owner.project_sandbox,
        registered_projects,
        kept_unsandboxed,
        sandbox_backend: match context.sandbox.backend() {
            cockpit_sandbox::Backend::Native(native) => Ok(native.describe()),
            cockpit_sandbox::Backend::Missing { reason } => Err(reason.clone()),
        },
        shared_desktop_refusal: context.sessions.shared_desktop_refusal(),
        providers: context.providers.clone(),
        controls: control_facts(context.admission.support()),
        session_controls: control_facts(context.admission.session_support()),
    })
}

fn control_facts(support: Vec<ControlSupport>) -> Vec<ControlFacts> {
    support
        .into_iter()
        .map(|support| ControlFacts {
            control: support.control.as_str().to_owned(),
            enforced: match support.availability {
                Availability::Supported { how } => Ok(how),
                Availability::Unsupported { why } => Err(why),
            },
        })
        .collect()
}

fn platform(platform: &cockpit_sandbox::Platform) -> cockpit_readiness::Platform {
    match platform {
        cockpit_sandbox::Platform::Linux => cockpit_readiness::Platform::Linux,
        cockpit_sandbox::Platform::MacOs => cockpit_readiness::Platform::MacOs,
        cockpit_sandbox::Platform::Wsl2 { windows_drives, .. } => {
            cockpit_readiness::Platform::Wsl2 {
                windows_drives: windows_drives.clone(),
            }
        }
        cockpit_sandbox::Platform::Unsupported(name) => {
            cockpit_readiness::Platform::Unsupported(name.clone())
        }
    }
}

/// The registered checkout holding `dir` (canonical), the innermost when clones nest, and the directory
/// the project's configuration is read from: that checkout's root, else `dir` itself.
async fn checkout_of(
    dir: &Path,
    database: &cockpit_turso::Database,
) -> Result<(PathBuf, Option<cockpit_projects::Checkout>), String> {
    let read = database.read().await.map_err(|error| error.to_string())?;
    let checkouts = cockpit_projects::checkouts(&read, None)
        .await
        .map_err(|error| error.to_string())?;
    let checkout = checkouts
        .into_iter()
        .filter(|checkout| dir.starts_with(&checkout.path))
        .max_by_key(|checkout| checkout.path.components().count());
    match checkout {
        Some(checkout) => Ok((checkout.path.clone(), Some(checkout))),
        None => Ok((dir.to_path_buf(), None)),
    }
}

/// Where `project`'s checkouts may push: the hosts the forge adapters declare for Git pushes,
/// those the project's grants reach, and those whose grant carries the push right (#153).
async fn push_facts(
    database: &cockpit_turso::Database,
    secret_scanner: &cockpit_projects::SecretScanner,
    project: &str,
) -> Result<PushFacts, String> {
    let read = database.read().await.map_err(|error| error.to_string())?;
    let grants = cockpit_sandbox::network_grants(&read, Some(project))
        .await
        .map_err(|error| error.to_string())?;
    let bound = cockpit_sandbox::push_hosts(&read, project)
        .await
        .map_err(|error| error.to_string())?;
    drop(read);
    let declared = crate::forges::declared_push_hosts();
    let reached = declared
        .iter()
        .filter(|host| {
            let (name, port) = crate::forges::name_and_port(host);
            grants.iter().any(|grant| {
                matches!(
                    &grant.target,
                    cockpit_sandbox::NetworkTarget::Host { host, port: granted } if host == name && *granted == port
                )
            })
        })
        .map(ToString::to_string)
        .collect();
    let bound: Vec<String> = crate::forges::push_hosts(&bound)
        .iter()
        .map(ToString::to_string)
        .collect();
    // Only a project whose agents may push needs gitleaks, so only its report runs it.
    let gitleaks = if bound.is_empty() {
        None
    } else {
        Some(version_of(secret_scanner.clone()).await)
    };
    Ok(PushFacts {
        reached,
        bound,
        declared: declared.iter().map(ToString::to_string).collect(),
        gitleaks,
    })
}

/// `gitleaks version`, run off the async workers since it starts a program.
async fn version_of(secret_scanner: cockpit_projects::SecretScanner) -> Result<String, String> {
    tokio::task::spawn_blocking(move || secret_scanner.version())
        .await
        .unwrap_or_else(|error| Err(format!("`gitleaks version` did not finish: {error}")))
}

/// Trust as `cockpit-projects` decides it, from the owner's `projects.trusted` read now.
fn checkout_facts(
    config: &cockpit_config::EffectiveConfig,
    checkout: cockpit_projects::Checkout,
) -> CheckoutFacts {
    let trusted = cockpit_projects::resolve_trusted_roots(config.trusted_projects.value.clone());
    let trust = match cockpit_projects::trust(&checkout, &trusted) {
        cockpit_projects::Trust::Trusted => Trust::Trusted,
        cockpit_projects::Trust::Inherited { from } => Trust::Inherited { from },
        cockpit_projects::Trust::Untrusted => Trust::Untrusted,
        cockpit_projects::Trust::NeverForReview => Trust::NeverForReview,
    };
    CheckoutFacts {
        project: checkout.project.as_str().to_owned(),
        project_root: checkout.project_root,
        trust,
    }
}

/// Every preset with the capabilities its agent steps need, by their protocol names.
fn presets() -> Vec<PresetFacts> {
    cockpit_workflows::presets()
        .into_iter()
        .map(|preset| {
            let mut capabilities: Vec<String> = Vec::new();
            for capability in preset
                .steps
                .iter()
                .flat_map(|step| step.required_capabilities)
            {
                let name = capability.as_str().to_owned();
                if !capabilities.contains(&name) {
                    capabilities.push(name);
                }
            }
            PresetFacts {
                name: preset.name.to_owned(),
                capabilities,
            }
        })
        .collect()
}

/// The `docker` on the daemon's `PATH`, asked for its engine.
fn probe_docker() -> Result<cockpit_readiness::DockerEngine, String> {
    cockpit_containers::probe_docker(Path::new("docker"), cockpit_containers::DOCKER_DEADLINE)
        .map(docker_engine)
}

pub(crate) fn docker_engine(
    engine: cockpit_containers::EngineInfo,
) -> cockpit_readiness::DockerEngine {
    cockpit_readiness::DockerEngine {
        id: engine.id,
        name: engine.name,
        server_version: engine.server_version,
        rootless: engine.rootless,
        in_desktop_vm: engine.in_desktop_vm,
        cgroup_driver: engine.cgroup_driver,
        enforces_memory_limit: engine.enforces_memory_limit,
        enforces_cpu_quota: engine.enforces_cpu_quota,
    }
}

/// The launch gates of a session of each wired provider in `dir` (#1250): a session names
/// its provider, so each one's launch is what a session could get.
async fn launches(
    context: &Context,
    dir: &Path,
) -> Result<Vec<cockpit_readiness::LaunchFacts>, String> {
    let mut all = Vec::new();
    let probes_end = std::time::Instant::now() + PROBE_BUDGET;
    for provider in &context.sign_in_providers {
        let preflight = context
            .sessions
            .sandbox_preflight(dir.to_path_buf(), Some(provider.name().as_str()))
            .await
            .map_err(|error| format!("{}: {error}", provider.name()))?;
        let mut facts = launch_facts(&preflight);
        facts.probe = probe(context, &preflight, probes_end).await;
        all.push(facts);
    }
    Ok(all)
}

/// How long every provider's probe launch together may take, well inside the minute
/// `torlek doctor` waits for its whole report.
const PROBE_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// `torlek doctor`'s probe launch in a sandboxed profile that was built (#833), ending by
/// `until`; `None` for any other, which runs nothing to probe.
async fn probe(
    context: &Context,
    preflight: &cockpit_sessions::SandboxPreflight,
    until: std::time::Instant,
) -> Option<cockpit_readiness::Probe> {
    if preflight.setting != cockpit_config::AgentSandbox::Required {
        return None;
    }
    let Some(Ok(prepared)) = &preflight.profile else {
        return None;
    };
    Some(
        match context.sessions.probe_launch(prepared.clone(), until).await {
            cockpit_sessions::ProbeLaunch::Passed(checked) => {
                cockpit_readiness::Probe::Passed(checked)
            }
            cockpit_sessions::ProbeLaunch::Failed(found) => cockpit_readiness::Probe::Failed(found),
            cockpit_sessions::ProbeLaunch::NotRun(reason) => {
                cockpit_readiness::Probe::NotRun(reason)
            }
        },
    )
}

/// The launch gates' facts as `cockpit-readiness` assesses them (#1250).
pub(crate) fn launch_facts(
    preflight: &cockpit_sessions::SandboxPreflight,
) -> cockpit_readiness::LaunchFacts {
    cockpit_readiness::LaunchFacts {
        provider: preflight.provider.clone(),
        setting: preflight.setting,
        setting_key: preflight.setting_key.clone(),
        desktop: preflight.desktop,
        command: preflight.command.clone(),
        backend: preflight.backend.clone(),
        shared_desktop_refusal: preflight.shared_desktop_refusal.clone(),
        account: preflight.account.clone(),
        passed_over: preflight.passed_over.clone(),
        binds_sign_in: preflight.binds_sign_in,
        github: preflight.has_github_token.clone(),
        toolchains: preflight.toolchains.as_ref().map(|tools| {
            tools
                .as_ref()
                .map(|tools| cockpit_readiness::Toolchains {
                    ecosystems: tools.ecosystems.clone(),
                    install_roots: tools.install_roots.clone(),
                })
                .map_err(Clone::clone)
        }),
        trust: match &preflight.trust {
            cockpit_sessions::HarnessTrust::Recorded { from } => {
                cockpit_readiness::HarnessTrust::Recorded { from: from.clone() }
            }
            cockpit_sessions::HarnessTrust::OwnersHome => {
                cockpit_readiness::HarnessTrust::OwnersHome
            }
            cockpit_sessions::HarnessTrust::Refused { reason } => {
                cockpit_readiness::HarnessTrust::Refused {
                    reason: reason.clone(),
                }
            }
            cockpit_sessions::HarnessTrust::NeverForReview => {
                cockpit_readiness::HarnessTrust::NeverForReview
            }
        },
        profile: preflight.profile.as_ref().map(|profile| {
            profile
                .as_ref()
                .map(|prepared| {
                    crate::sessions::evidence_view(prepared.evidence.clone())
                        .lines()
                        .into_iter()
                        .next()
                        .expect("evidence lines start with its enforcement")
                })
                .map_err(Clone::clone)
        }),
        probe: None,
    }
}

pub(crate) fn requirement_view(requirement: cockpit_readiness::Requirement) -> RequirementView {
    RequirementView {
        name: requirement.name,
        status: match requirement.status {
            Status::Available => ReadinessStatusView::Available,
            Status::NeedsAuthorization => ReadinessStatusView::NeedsAuthorization,
            Status::MissingPrerequisite => ReadinessStatusView::MissingPrerequisite,
            Status::Unsupported => ReadinessStatusView::Unsupported,
            Status::Unknown => ReadinessStatusView::Unknown,
        },
        detail: requirement.detail,
        next: requirement.next,
    }
}
