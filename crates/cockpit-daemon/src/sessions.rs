//! Routes the session commands to `cockpit-sessions` and converts its types to the wire at
//! this boundary, and runs its periodic pass. The rules live in that crate; this file maps.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use cockpit_protocol::{
    AgentExitView, AppliedSettingView, Command, DESKTOP_SESSION_VARIABLES, ErrorCode,
    ExitStatusView, LaunchKindView, LaunchView, Outcome, ProtocolError, QuotaStopCauseView,
    QuotaStopStatusView, QuotaStopView, Reply, SandboxEnforcementView, SandboxEvidenceView,
    SandboxRuleView, SessionFailure, SessionStateView, SessionView, StopTargetView, TaskBudgetView,
};
use cockpit_sessions::{
    DesktopSession, Error, ExitStatus, LaunchKind, QuotaStopResolution, Restored, Session,
    SessionId, SessionState, Sessions, StartRequest, StopCause, StopTarget, WakeCause,
};

use cockpit_authorization::SessionId as TaskSession;
use cockpit_tasks::SessionWork;

use crate::approvals::{Answer, Failed, job};
use crate::coordination;
use crate::routes::{Route, WorkClass, refusal};

/// The route for one of the session commands; `routes.rs` sends only those here. Listing
/// is a read and runs in the control lane; ending and sleeping only stop an agent, so they
/// run in the stop lane; every other command may launch an agent, so it runs in the bulk lane.
pub(crate) fn route(command: Command, sessions: Arc<Sessions>) -> Route {
    let class = match command {
        Command::SessionList { .. }
        | Command::SessionSandbox { .. }
        | Command::SessionSandboxRecord { .. }
        | Command::SandboxShow { .. } => WorkClass::Control,
        Command::SessionEnd { .. }
        | Command::SessionSleep { .. }
        | Command::SessionCancel { .. } => WorkClass::Stop,
        _ => WorkClass::Bulk,
    };
    let job: crate::Job = match command {
        Command::SessionList { ended } => job(async move {
            let inputs = card_inputs(&sessions).await?;
            let mut views = Vec::new();
            for session in sessions.list(ended).await? {
                views.push(current_view(&sessions, &session, &inputs).await?);
            }
            Ok(Reply::Sessions { sessions: views })
        }),
        Command::SessionNew {
            dir,
            agent,
            prompt,
            clone,
            model,
            effort,
            compaction_threshold,
        } => job(async move {
            let inputs = card_inputs(&sessions).await?;
            let started = sessions
                .start(StartRequest {
                    dir: dir.into(),
                    provider: agent,
                    first_message: prompt,
                    clone_branch: clone,
                    model,
                    effort,
                    compaction_threshold,
                    started_by: None,
                })
                .await?;
            let mut view = current_view(&sessions, &started, &inputs).await?;
            // A launch on an account found its credential or its granted login (#59).
            let runs_on_account = started
                .launch
                .as_ref()
                .is_some_and(|launch| launch.account.is_some());
            if !runs_on_account {
                view.sign_in_needed = sign_in_needed(&sessions, &started).await;
            }
            Ok(Reply::Session {
                session: Box::new(view),
            })
        }),
        Command::SessionRestartAll => job(async move {
            // Read before restarting: a failed read must not report a restart that ran.
            let inputs = card_inputs(&sessions).await?;
            let outcome = sessions.restart_all().await?;
            // A restarted agent was just launched on the current start files.
            let restarted = outcome
                .restarted
                .iter()
                .map(|session| session_view(session, Vec::new(), &inputs))
                .collect();
            let deferred = outcome
                .deferred
                .into_iter()
                .map(|(session, changed)| session_view(&session, changed, &inputs))
                .collect();
            let failed = outcome
                .failed
                .iter()
                .map(|(id, error)| SessionFailure {
                    session: id.to_string(),
                    error: protocol_error(error),
                })
                .collect();
            Ok(Reply::RestartedAll {
                restarted,
                deferred,
                failed,
            })
        }),
        Command::SessionSend { session, message } => job(async move {
            let id = SessionId::parse(&session)?;
            // The note never stops the owner's message: one that cannot be read is logged,
            // and the message goes without it.
            let held = match held_for(&sessions, &id).await {
                Ok(held) => held,
                Err(Failed(error)) => {
                    tracing::error!(
                        session = id.as_str(),
                        error = error.message,
                        "reading the coordinator messages held for a session failed"
                    );
                    Vec::new()
                }
            };
            let message = coordination::with_overtake_note(message, &held);
            sessions
                .submit(&id, &message, cockpit_sessions::Addressed::Owner)
                .await?;
            // The message is delivered: failing the reply now would tell the owner it was not.
            if let Err(Failed(error)) =
                coordination::record_overtaken(sessions.database(), &held).await
            {
                tracing::error!(
                    session = id.as_str(),
                    error = error.message,
                    "recording the coordinator messages an owner's message overtook failed"
                );
            }
            Ok(Reply::SessionAction {
                session,
                held: held.into_iter().map(|held| held.view).collect(),
            })
        }),
        Command::SessionCancel { session } => job(async move {
            let id = SessionId::parse(&session)?;
            sessions.cancel(&id).await?;
            Ok(Reply::SessionAction {
                session,
                held: Vec::new(),
            })
        }),
        Command::SessionRestart { session } => one(session, sessions, |sessions, id| async move {
            sessions.restart(&id).await
        }),
        Command::SessionSleep { session } => one(session, sessions, |sessions, id| async move {
            sessions.sleep(&id).await
        }),
        Command::SessionWake { session } => one(session, sessions, |sessions, id| async move {
            sessions.wake(&id, WakeCause::Owner).await
        }),
        Command::SessionResume { session } => one(session, sessions, |sessions, id| async move {
            sessions.resume(&id).await
        }),
        Command::SessionEnd { session } => one(session, sessions, |sessions, id| async move {
            sessions.end(&id).await
        }),
        Command::SessionEndFinished { only } => job(end_finished(sessions, only)),
        Command::SessionSandbox { session } => job(async move {
            let id = SessionId::parse(&session)?;
            let evidence = sessions.sandbox_evidence(&id).await?;
            Ok(Reply::SessionSandbox {
                evidence: evidence.map(|evidence| Box::new(evidence_view(evidence))),
            })
        }),
        Command::SessionSandboxRecord {
            session,
            client_identity,
            observations,
        } => job(async move {
            let id = SessionId::parse(&session)?;
            let evidence = sessions
                .record_sandbox_observations(&id, &client_identity, &observations)
                .await?;
            Ok(Reply::SessionSandbox {
                evidence: Some(Box::new(evidence_view(evidence))),
            })
        }),
        Command::SandboxShow { dir, agent } => job(async move {
            let preflight = sessions
                .sandbox_preflight(dir.into(), agent.as_deref())
                .await?;
            let gates =
                cockpit_readiness::launch_gates(&crate::readiness::launch_facts(&preflight))
                    .into_iter()
                    .map(crate::readiness::requirement_view)
                    .collect();
            let Some(Ok(prepared)) = preflight.profile else {
                return Ok(Reply::SandboxProfile {
                    gates,
                    evidence: None,
                    command: Vec::new(),
                });
            };
            let command = std::iter::once(prepared.program.into_os_string())
                .chain(prepared.arguments)
                .map(|word| word.to_string_lossy().into_owned())
                .collect();
            Ok(Reply::SandboxProfile {
                gates,
                evidence: Some(Box::new(evidence_view(prepared.evidence))),
                command,
            })
        }),
        Command::SessionLink { session, url } => {
            one(session, sessions, |sessions, id| async move {
                sessions.link(&id, &url).await
            })
        }
        Command::SessionBudget { session, budget } => {
            let minutes = match budget {
                TaskBudgetView::NoLimit => None,
                TaskBudgetView::Minutes(minutes) => Some(minutes),
            };
            one(session, sessions, move |sessions, id| async move {
                sessions.budget(&id, minutes).await
            })
        }
        other => {
            tracing::error!(
                ?other,
                "a non-session command was routed to the session handler"
            );
            return Route::Answer(refusal(
                ErrorCode::Internal,
                "the daemon routed this command to the wrong handler",
            ));
        }
    };
    Route::Run { class, job }
}

/// Records the owner's desktop session variables for later launches (#307). A name outside
/// [`DESKTOP_SESSION_VARIABLES`] is refused, so the import cannot add other variables to
/// every agent, and so is a value with a NUL byte, which no launch could pass on.
pub(crate) fn import_desktop_session(
    variables: std::collections::BTreeMap<String, String>,
    sessions: Arc<Sessions>,
) -> Route {
    if let Some(unknown) = variables
        .keys()
        .find(|name| !DESKTOP_SESSION_VARIABLES.contains(&name.as_str()))
    {
        return Route::Answer(refusal(
            ErrorCode::InvalidArgument,
            &format!(
                "{unknown} is not a desktop session variable; the import takes {}",
                DESKTOP_SESSION_VARIABLES.join(", ")
            ),
        ));
    }
    if let Some(name) = variables
        .iter()
        .find_map(|(name, value)| value.contains('\0').then_some(name))
    {
        return Route::Answer(refusal(
            ErrorCode::InvalidArgument,
            &format!("{name} holds a NUL byte"),
        ));
    }
    Route::Run {
        class: WorkClass::Control,
        job: Box::pin(async move {
            sessions.import_desktop_environment(
                variables
                    .into_iter()
                    .map(|(name, value)| (name.into(), value.into()))
                    .collect(),
            );
            Outcome::Ok(Reply::DesktopSessionImported {
                withheld: sessions.desktop_session() == DesktopSession::Withheld,
            })
        }),
    }
}

/// Re-reads the owner's configuration file and applies its session settings to later
/// launches and passes (#354). An invalid file is refused and the settings in force stay.
pub(crate) fn reload_config(
    environment: cockpit_config::Environment,
    sessions: Arc<Sessions>,
    reloads: Arc<tokio::sync::Mutex<()>>,
) -> Route {
    Route::Run {
        class: WorkClass::Control,
        job: job(async move {
            let _one_reload_at_a_time = reloads.lock().await;
            let loaded =
                tokio::task::spawn_blocking(move || cockpit_config::load(&environment, None, &[]))
                    .await
                    .expect("loading the configuration does not panic");
            let config = loaded.map_err(|error| {
                tracing::warn!(%error, "config reload refused: the owner configuration is invalid");
                Failed(ProtocolError {
                    code: ErrorCode::InvalidArgument,
                    message: format!(
                        "the owner configuration is invalid, so nothing changed: {error}"
                    ),
                    unblock: Some(cockpit_protocol::Unblock {
                        action: "fix the owner configuration file, then reload again".to_owned(),
                        by: cockpit_protocol::UnblockedBy::Owner,
                    }),
                })
            })?;
            let applied = config.session_settings();
            let before = sessions.apply_owner_settings(applied.clone());
            tracing::info!(
                ?before,
                ?applied,
                "the owner's session settings were reloaded"
            );
            if (before.sandbox, &before.project_sandbox)
                != (applied.sandbox, &applied.project_sandbox)
            {
                crate::serve::log_sandbox_settings(&config, sessions.sandbox().backend());
            }
            Ok(Reply::ConfigReloaded {
                settings: applied_settings(&before, &applied),
            })
        }),
    }
}

/// Every setting either holds, with its value before and after: a project's exception may be
/// in one alone (#1520).
fn applied_settings(
    before: &cockpit_config::SessionSettings,
    applied: &cockpit_config::SessionSettings,
) -> Vec<AppliedSettingView> {
    let unset = || cockpit_config::UNSET.to_owned();
    let mut replaced: std::collections::BTreeMap<String, String> =
        before.rendered().into_iter().collect();
    let mut settings: Vec<AppliedSettingView> = applied
        .rendered()
        .into_iter()
        .map(|(key, value)| AppliedSettingView {
            before: replaced.remove(&key).unwrap_or_else(unset),
            key,
            value,
        })
        .collect();
    settings.extend(
        replaced
            .into_iter()
            .map(|(key, before)| AppliedSettingView {
                key,
                value: unset(),
                before,
            }),
    );
    settings
}

/// The job for an operation on the one session `session` names.
fn one<Operation>(
    session: String,
    sessions: Arc<Sessions>,
    operation: impl FnOnce(Arc<Sessions>, SessionId) -> Operation + Send + 'static,
) -> crate::Job
where
    Operation: Future<Output = Result<Session, Error>> + Send + 'static,
{
    job(async move {
        let id = SessionId::parse(&session)?;
        // Read before the operation: a failed read must not report an operation that ran.
        let inputs = card_inputs(&sessions).await?;
        let changed = operation(Arc::clone(&sessions), id).await?;
        reply(&sessions, &changed, &inputs).await
    })
}

impl From<Error> for Failed {
    fn from(error: Error) -> Failed {
        Failed(protocol_error(&error))
    }
}

/// `session-end-finished`: ends each finished session that has not ended (of `only`, when
/// given), one at a time; one that cannot end is listed with why and does not stop the
/// others. Each is checked again just before it ends, so one that took an item while another
/// was ending is kept.
async fn end_finished(sessions: Arc<Sessions>, only: Option<Vec<String>>) -> Answer {
    let inputs = card_inputs(&sessions).await?;
    let candidates: Vec<Session> = sessions
        .list(false)
        .await?
        .into_iter()
        .filter(|session| {
            only.as_ref()
                .is_none_or(|only| only.iter().any(|id| id == session.id.as_str()))
                && is_finished(session, &inputs.items)
        })
        .collect();
    let mut ended = Vec::new();
    let mut failed = Vec::new();
    for session in candidates {
        let current = sessions.get(&session.id).await?;
        if !is_finished(&current, &task_work(&sessions).await?) {
            continue;
        }
        match sessions.end(&session.id).await {
            Ok(over) => ended.push(session_view(&over, Vec::new(), &inputs)),
            Err(error) => failed.push(SessionFailure {
                session: session.id.to_string(),
                error: protocol_error(&error),
            }),
        }
    }
    Ok(Reply::EndedFinished { ended, failed })
}

/// What session cards show besides the sessions themselves, read once per answer in one
/// transaction: each session's items, as the task list records them, and its coordinator
/// grants and latest inbound message (#410).
pub(crate) struct CardInputs {
    items: HashMap<TaskSession, SessionWork>,
    coordination: coordination::Notes,
    /// Each session's latest quota stop, by session id (#158).
    quota_stops: HashMap<String, cockpit_sessions::QuotaStop>,
}

/// The coordinator messages an owner's message to `id` sent now overtakes (#897).
async fn held_for(sessions: &Sessions, id: &SessionId) -> Result<Vec<coordination::Held>, Failed> {
    let read = sessions.database().read().await.map_err(Error::from)?;
    coordination::held_for(&read, id.as_str()).await
}

pub(crate) async fn card_inputs(sessions: &Sessions) -> Result<CardInputs, Failed> {
    let read = sessions.database().read().await.map_err(Error::from)?;
    Ok(CardInputs {
        items: cockpit_tasks::session_work(&read).await?,
        coordination: coordination::notes(&read).await?,
        quota_stops: cockpit_sessions::latest_quota_stops(&read)
            .await?
            .into_iter()
            .map(|stop| (stop.session.as_str().to_owned(), stop))
            .collect(),
    })
}

/// Each session's items alone: what the finished label needs.
async fn task_work(sessions: &Sessions) -> Result<HashMap<TaskSession, SessionWork>, Failed> {
    let read = sessions.database().read().await.map_err(Error::from)?;
    Ok(cockpit_tasks::session_work(&read).await?)
}

/// The finished label (#157, decided in #201): the task list, never the agent's own state,
/// says the session's work is done. It is doing no item and finished one since its latest
/// launch made to give it work (#226; #269, decided in #312), so a session relaunched to keep
/// working is not finished until it finishes new work, while a restore or a start-file
/// restart keeps the label. Both are ordered by their commits, never by the clock (#273). A
/// session mid-launch, mid-stop, failed or ended is not labelled: the failed one needs the
/// owner, the ended one has nothing left to exit.
pub(crate) fn is_finished(session: &Session, items: &HashMap<TaskSession, SessionWork>) -> bool {
    let id = TaskSession::new(session.id.as_str())
        .expect("a session id is never empty, so it is a valid task-list session id");
    items
        .get(&id)
        .is_some_and(|work| is_finished_with(session, work))
}

/// [`is_finished`] with the session's own items (`cockpit_tasks::work_of`), for a decision
/// about one session (#713).
pub(crate) fn is_finished_with(session: &Session, work: &SessionWork) -> bool {
    if matches!(
        session.state,
        SessionState::Launching
            | SessionState::Stopping { .. }
            | SessionState::Failed
            | SessionState::Ended
    ) {
        return false;
    }
    let Some(launch_order) = session.working_launch_order else {
        return false;
    };
    work.doing == 0
        && work
            .last_finished_order
            .is_some_and(|finish_order| finish_order > launch_order)
}

pub(crate) fn protocol_error(error: &Error) -> ProtocolError {
    let code = error_code(error);
    if code == ErrorCode::Internal {
        tracing::error!(%error, "a session command failed");
    }
    ProtocolError::new(code, error.to_string())
}

fn error_code(error: &Error) -> ErrorCode {
    match error {
        Error::InvalidSessionId { .. }
        | Error::InvalidLink { .. }
        | Error::EmptyBudget
        | Error::InvalidMessage { .. }
        | Error::InvalidValue(_)
        | Error::ProviderNeeded { .. } => ErrorCode::InvalidArgument,
        Error::SandboxObservations(cockpit_sandbox::ObservationError::Invalid(_)) => {
            ErrorCode::InvalidArgument
        }
        Error::SandboxObservations(
            cockpit_sandbox::ObservationError::StaleLaunch
            | cockpit_sandbox::ObservationError::AlreadyRecorded,
        ) => ErrorCode::Conflict,
        Error::UnknownSession { .. }
        | Error::UnknownProvider { .. }
        | Error::NotInProject { .. } => ErrorCode::NotFound,
        Error::WrongState { .. }
        | Error::CannotResume { .. }
        | Error::SleepRefused { .. }
        | Error::LaunchInProgress { .. }
        | Error::TerminalBusy { .. }
        | Error::StopUnconfirmed { .. }
        | Error::AgentSuspended { .. } => ErrorCode::Conflict,
        Error::StepsBusy { .. } | Error::SessionBusy { .. } => ErrorCode::Busy,
        Error::UnknownConversation { .. }
        | Error::DeliveryUnconfirmed { .. }
        | Error::Provider(_)
        | Error::TmuxUnavailable { .. }
        | Error::Sandbox(_)
        | Error::StartLeavesSandbox { .. }
        | Error::GithubToken { .. }
        | Error::ProviderCredential { .. }
        | Error::AccountUnavailable { .. }
        | Error::AccountUnusable { .. }
        | Error::LoginInUse { .. }
        | Error::NoPortBlock { .. }
        | Error::SignIn { .. }
        | Error::LoginGrantRefused { .. } => ErrorCode::Refused,
        Error::LoginGrantStore(cockpit_sandbox::LoginGrantError::Refused(
            cockpit_sandbox::LoginGrantRefusal::NotFound { .. },
        )) => ErrorCode::NotFound,
        Error::LoginGrantStore(cockpit_sandbox::LoginGrantError::Refused(_)) => ErrorCode::Conflict,
        Error::Projects(error) => crate::projects::error_code(error),
        _ => ErrorCode::Internal,
    }
}

pub(crate) fn evidence_view(evidence: cockpit_sandbox::Evidence) -> SandboxEvidenceView {
    SandboxEvidenceView {
        enforcement: match evidence.enforcement {
            cockpit_sandbox::Enforcement::Sandboxed {
                backend,
                engine,
                client_identity,
            } => SandboxEnforcementView::Sandboxed {
                backend,
                engine,
                client_identity,
            },
            cockpit_sandbox::Enforcement::Unsandboxed { reason } => {
                SandboxEnforcementView::Unsandboxed { reason }
            }
        },
        platform: evidence.platform,
        rules: evidence
            .rules
            .into_iter()
            .map(|rule| SandboxRuleView {
                rule: rule.rule,
                enforced_by: rule.enforced_by,
            })
            .collect(),
        observed: evidence.observed,
    }
}

/// The restart contract's sessions step: reopen what was active, before accepting.
pub(crate) async fn restore(sessions: &Sessions) -> Result<(), Error> {
    let restored = sessions.restore().await?;
    for outcome in &restored {
        match outcome {
            Restored::StillRunning(id) => tracing::info!(session = %id, "a session still runs"),
            Restored::Reopened(id) => tracing::info!(session = %id, "reopened a session"),
            Restored::StopFinished(id, state) => {
                tracing::info!(session = %id, %state, "finished a session's stop");
            }
            Restored::StopNotFinished(id, reason) => {
                tracing::warn!(session = %id, reason, "a session's stop could not be finished");
            }
            Restored::Failed(id, reason) => {
                tracing::warn!(session = %id, reason, "a session could not be restored");
            }
            Restored::Deferred(id, reason) => {
                tracing::warn!(session = %id, reason, "a session's restore was deferred");
            }
        }
    }
    tracing::info!(sessions = restored.len(), "restored sessions");
    Ok(())
}

/// The sessions' periodic pass: exits, idle sleep, asleep expiry, every `interval`; the exits
/// also every `exit_sweep` when `interval` is longer. Runs until aborted.
pub(crate) async fn tick_forever(
    sessions: Arc<Sessions>,
    interval: Duration,
    exit_sweep: Duration,
) {
    // The first pass waits one interval: startup's restore has just reconciled every active
    // session, so a pass at once would only repeat it, racing the startup scheduling pass
    // for the same sessions (#816).
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Not at once: two ready intervals would push the first tick, which holds each session's
    // lock, past startup into the owner's first send or cancel.
    let mut sweeps = tokio::time::interval_at(tokio::time::Instant::now() + exit_sweep, exit_sweep);
    sweeps.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let is_sweeping = interval > exit_sweep;
    loop {
        let pass = tokio::select! {
            _ = ticks.tick() => sessions.tick().await,
            _ = sweeps.tick(), if is_sweeping => sessions.sweep_exits().await,
        };
        match pass {
            Ok(report) => log_tick(&report),
            Err(error) => tracing::error!(%error, "the sessions' periodic pass failed"),
        }
    }
}

fn log_tick(report: &cockpit_sessions::TickReport) {
    for id in &report.exited {
        tracing::info!(session = %id, "a session's agent exited; it ended");
    }
    for id in &report.failed {
        tracing::warn!(session = %id, "a session's agent exited with a failure; it failed");
    }
    for id in &report.terminal_lost {
        tracing::warn!(session = %id, "a session's terminal is gone; it failed");
    }
    for id in &report.slept {
        tracing::info!(session = %id, "an idle session went to sleep");
    }
    for id in &report.expired {
        tracing::info!(session = %id, "an asleep session expired; it ended");
    }
    for id in &report.restarted {
        tracing::info!(session = %id, "a deferred restart ran at the end of a turn");
    }
    for id in &report.switched {
        tracing::info!(session = %id, "a quota-stopped session relaunched on its next account");
    }
    for id in &report.unreported {
        tracing::warn!(session = %id, "a new agent never reported; it waits on the owner");
    }
    for id in &report.agentless {
        tracing::warn!(
            session = %id,
            "a session runs with no agent in its terminal; it waits on the owner"
        );
    }
    for id in &report.resumed {
        tracing::warn!(session = %id, "a session's agent was suspended (Ctrl+Z); it was resumed");
    }
    for (id, reason) in &report.errors {
        tracing::warn!(session = %id, reason, "a session's periodic step failed");
    }
}

pub(crate) async fn session_reply(sessions: &Sessions, session: &Session) -> Answer {
    let inputs = card_inputs(sessions).await?;
    let mut view = current_view(sessions, session, &inputs).await?;
    view.kept_sandbox = sessions.kept_sandbox(session).await?;
    Ok(Reply::Session {
        session: Box::new(view),
    })
}

async fn reply(sessions: &Sessions, session: &Session, inputs: &CardInputs) -> Answer {
    Ok(Reply::Session {
        session: Box::new(current_view(sessions, session, inputs).await?),
    })
}

/// The session's view with the start files that changed since its launch, compared now.
pub(crate) async fn current_view(
    sessions: &Sessions,
    session: &Session,
    inputs: &CardInputs,
) -> Result<SessionView, Error> {
    let changed = sessions.changed_start_files(session).await?;
    Ok(session_view(session, changed, inputs))
}

pub(crate) fn state_view(state: SessionState) -> SessionStateView {
    match state {
        SessionState::Launching => SessionStateView::Launching,
        SessionState::Running => SessionStateView::Running,
        SessionState::Stopping { to } => SessionStateView::Stopping {
            to: match to {
                StopTarget::Asleep => StopTargetView::Asleep,
                StopTarget::Ended => StopTargetView::Ended,
                StopTarget::Restart => StopTargetView::Restart,
            },
        },
        SessionState::Asleep => SessionStateView::Asleep,
        SessionState::Ended => SessionStateView::Ended,
        SessionState::Failed => SessionStateView::Failed,
    }
}

fn session_view(
    session: &Session,
    changed_start_files: Vec<String>,
    inputs: &CardInputs,
) -> SessionView {
    SessionView {
        id: session.id.to_string(),
        agent: session.provider.to_string(),
        checkout: session.checkout.0,
        holds_checkout: session.holds_checkout,
        working_dir: session.working_dir.to_string_lossy().into_owned(),
        conversation: session.conversation.as_ref().map(ToString::to_string),
        model: session.model.clone(),
        effort: session.effort.clone(),
        budget_minutes: session.budget_minutes,
        budget_spent: session.is_budget_spent,
        design_link: session.design_link.clone(),
        state: state_view(session.state),
        reason: session.reason.clone(),
        revision: session.revision,
        created_at: session.created_at,
        changed_at: session.changed_at,
        launch: session.launch.as_ref().map(|launch| LaunchView {
            number: launch.number,
            kind: match launch.kind {
                LaunchKind::Start => LaunchKindView::Start,
                LaunchKind::Restart => LaunchKindView::Restart,
                LaunchKind::Wake => LaunchKindView::Wake,
                LaunchKind::Resume => LaunchKindView::Resume,
                LaunchKind::Restore => LaunchKindView::Restore,
            },
            launched_at: launch.launched_at,
            account: launch.account.clone(),
            switched_from: launch.switched_from.clone(),
            passed_over: launch.passed_over.clone(),
            harness_trust: launch.harness_trust.clone(),
        }),
        exit: session.exit.as_ref().map(|exit| AgentExitView {
            status: match exit.status {
                ExitStatus::Code(code) => ExitStatusView::Code { code },
                ExitStatus::Signal => ExitStatusView::Signal,
                ExitStatus::Unknown => ExitStatusView::Unknown,
            },
            output: exit.output.clone(),
        }),
        changed_start_files,
        restart_pending: session.restart_pending,
        finished: is_finished(session, &inputs.items),
        coordinator_grants: inputs.coordination.grants_of(session.id.as_str()),
        inbound_message: inputs.coordination.inbound_message_of(session.id.as_str()),
        compaction_threshold: session.compaction_threshold.clone(),
        sign_in_needed: None,
        kept_sandbox: None,
        quota_stop: inputs
            .quota_stops
            .get(session.id.as_str())
            .map(|stop| Box::new(quota_stop_view(stop))),
    }
}

fn quota_stop_view(stop: &cockpit_sessions::QuotaStop) -> QuotaStopView {
    QuotaStopView {
        cause: match stop.cause {
            StopCause::Quota => QuotaStopCauseView::Quota,
            StopCause::Network => QuotaStopCauseView::Network,
        },
        stopped_at: stop.stopped_at,
        account: stop.account.clone(),
        resets_at: stop.resets_at,
        switched_at: stop.switched_at,
        inferred_from: stop.inferred_from.clone(),
        status: match &stop.resolution {
            None => QuotaStopStatusView::Waiting,
            Some(QuotaStopResolution::Resumed { at }) => QuotaStopStatusView::Resumed { at: *at },
            Some(QuotaStopResolution::Dropped { at, reason }) => QuotaStopStatusView::Dropped {
                at: *at,
                reason: reason.clone(),
            },
        },
    }
}

/// What `session new` tells the owner to set when the started session's provider has no
/// account with a credential its sandbox can add (#968, #59): the first account's files, or
/// the unusable credential a launch stops at. A signed-in login account is not offered: a
/// credential beside its login would refuse the launch, and the `passed over:` line already
/// names its grant. `None` when the launch found one, agents run unsandboxed or the state
/// cannot be read.
async fn sign_in_needed(sessions: &Sessions, started: &Session) -> Option<String> {
    use cockpit_config::{AccountLoginState, ProviderCredentialState};

    let provider = started.provider.as_str();
    // The session already started: a failed hint must not turn it into an error reply.
    match sessions.sandbox_evidence(&started.id).await {
        Ok(Some(cockpit_sandbox::Evidence {
            enforcement: cockpit_sandbox::Enforcement::Sandboxed { .. },
            ..
        })) => {}
        Ok(_) => return None,
        Err(error) => {
            tracing::warn!(session = %started.id, %error, "the sandboxed sign-in hint is not shown");
            return None;
        }
    }
    let accounts = match sessions.sandbox_credential_state(provider).await {
        Ok(accounts) => accounts,
        Err(error) => {
            tracing::warn!(%provider, %error, "the sandboxed sign-in hint is not shown");
            return None;
        }
    };
    // A launch takes the first account with a credential and stops at an unusable one.
    let mut first_missing = None;
    for account in &accounts {
        match &account.state {
            ProviderCredentialState::Configured { .. } => return None,
            ProviderCredentialState::Unusable { reason } => {
                return Some(format!(
                    "the credential of the {provider} provider's account {} is unusable: \
                     {reason}",
                    account.account
                ));
            }
            ProviderCredentialState::Missing { files } => {
                if !matches!(account.login, AccountLoginState::SignedIn { .. }) {
                    first_missing.get_or_insert((&account.account, files));
                }
            }
        }
    }
    let (account, files) = first_missing?;
    let variables: Vec<String> = files
        .iter()
        .filter_map(|file| file.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    let files: Vec<String> = files
        .iter()
        .map(|file| file.display().to_string())
        .collect();
    // The credential verbs save the default account's (#1251).
    if account == cockpit_config::DEFAULT_ACCOUNT {
        return Some(format!(
            "a sandboxed {provider} session never reads your own sign-in, so this one asks for \
             one it cannot keep; save one with `torlek provider credential set {provider} \
             --variable NAME`, NAME being {}, which writes one of {}, then start a new session",
            variables.join(" or "),
            files.join(", ")
        ));
    }
    let for_account = if account == cockpit_config::DEFAULT_ACCOUNT {
        String::new()
    } else {
        format!(" for account {account}")
    };
    Some(format!(
        "a sandboxed {provider} session never reads your own sign-in, so this one asks for one \
         it cannot keep; write one credential{for_account}, on one line, to one of {}, `chmod \
         600` it, then start a new session",
        files.join(", ")
    ))
}
