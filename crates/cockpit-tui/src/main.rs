//! `torlek-tui`: the two panes of the manager tmux session that `torlek tui` opens.
//!
//! - `--column --socket PATH --profile NAME --state-dir DIR --torlek PATH [--bell on|off]`:
//!   the TUI itself, talking to the daemon at the socket, naming its profile and logging under
//!   that profile's state directory. `--torlek` is the installed `torlek`, asked which release
//!   is installed and which newer one exists (#1497). The daemon passes `--bell` from the
//!   owner's `tui.attention_bell` (#682); left out, the bell rings. A newer release reopened in
//!   place (`R` in the version details) gets these same words.
//! - `--viewer`: what the viewer pane shows until a session is opened in it.
//!
//! Input never waits on the daemon (report 05): keys are read on their own thread, every
//! request runs in its own task, and answers come back to the loop as they arrive.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cockpit_client::{ClientError, Connection};
use cockpit_protocol::{Command, Reply};
use cockpit_tui::{App, FeedEvent, Key, draw, follow_feed, record_usage};
// Our own crossterm, not ratatui's re-export: only this one has the reader of #356.
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use tokio::sync::mpsc;

/// How often the TUI asks the daemon again for projects, the agents' reports, the approval
/// queue and the open task or workflow view, whatever the feed said. The feed's view stamps
/// (#706) bring a change at once; this catches what no commit records: the runner's memory and
/// a question's hold running out with the clock.
const REFRESH: Duration = Duration::from_secs(5);
const CONNECT_DEADLINE: Duration = Duration::from_secs(2);
const REQUEST_DEADLINE: Duration = Duration::from_secs(30);
const TUI_PROGRAM: &str = "torlek-tui";

const USAGE: &str =
    "usage: torlek-tui --column --socket PATH --profile NAME --state-dir DIR --torlek PATH [--bell on|off] | --viewer | --version
Start it with `torlek tui`, which opens the manager session.";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--version"] => {
            println!("torlek-tui {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        [
            "--column",
            "--socket",
            socket,
            "--profile",
            profile,
            "--state-dir",
            state_dir,
            "--torlek",
            torlek,
            bell_words @ ..,
        ] => {
            let Some(is_bell_on) = bell_choice(bell_words) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            let settings = Column {
                socket: PathBuf::from(socket),
                profile: (*profile).to_owned(),
                torlek: PathBuf::from(torlek),
                is_bell_on,
            };
            match column(settings, Path::new(state_dir)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(problem) => {
                    eprintln!("torlek-tui: {problem}");
                    ExitCode::FAILURE
                }
            }
        }
        ["--viewer"] => viewer(),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Whether the bell rings: on unless `--bell off` says otherwise; `None` for any other words.
fn bell_choice(words: &[&str]) -> Option<bool> {
    match words {
        [] | ["--bell", "on"] => Some(true),
        ["--bell", "off"] => Some(false),
        _ => None,
    }
}

fn viewer() -> ExitCode {
    println!("No session is open here. Select one on the left and press Enter.");
    loop {
        std::thread::park();
    }
}

enum Input {
    Key(Key),
    /// The terminal changed size: the manager may cross the phone width (#855).
    Resized,
    Answer(Box<(Sent, Result<Reply, String>)>),
    /// What the installed `torlek update status` printed (#1497).
    Installed(Result<String, String>),
    /// Whether the installed `torlek upgrade` started the upgrade the owner confirmed.
    UpgradeStarted(Result<(), String>),
}

/// What `torlek tui` told the column.
struct Column {
    socket: PathBuf,
    profile: String,
    /// The installed `torlek`, which an install replaces.
    torlek: PathBuf,
    is_bell_on: bool,
}

/// Why the TUI's loop ended without a failure.
enum Ended {
    /// The owner asked to run the installed release in this pane.
    Reopen,
}

/// A command on its way to the daemon, and whether it is part of a refresh.
struct Sent {
    command: Command,
    is_refresh: bool,
}

fn column(settings: Column, state_dir: &Path) -> Result<(), String> {
    let log_dir =
        cockpit_diagnostics::log_dir_in(state_dir, "tui").map_err(|error| error.to_string())?;
    let directives =
        cockpit_diagnostics::Directives::from_env().map_err(|error| error.to_string())?;
    let diagnostics =
        cockpit_diagnostics::start(cockpit_diagnostics::Options::new(log_dir, directives))
            .map_err(|error| error.to_string())?;
    tracing::dispatcher::set_global_default(diagnostics.dispatch().clone())
        .map_err(|error| error.to_string())?;
    tracing::info!(
        socket = %settings.socket.display(),
        profile = %settings.profile,
        is_bell_on = settings.is_bell_on,
        release = env!("CARGO_PKG_VERSION"),
        "the TUI started"
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start the runtime: {error}"))?;
    let mut terminal = ratatui::init();
    let torlek = settings.torlek.clone();
    // The base `torlek tui` resolved the profile's state directory from, in the owner's shell.
    let state_home = state_dir.parent().map(Path::to_path_buf);
    let outcome = runtime.block_on(run(&mut terminal, settings, state_home));
    ratatui::restore();
    let outcome = outcome.and_then(|Ended::Reopen| {
        tracing::info!("reopening on the installed release");
        // Flushed before this process is replaced.
        drop(diagnostics);
        Err(reopen(&torlek))
    });
    if let Err(problem) = &outcome {
        tracing::error!(problem, "the TUI stopped");
    }
    outcome
}

/// Replaces this process with the installed release's TUI, in the same pane and with the same
/// words; returns only why it could not.
fn reopen(torlek: &Path) -> String {
    let installed = match torlek.canonicalize() {
        Ok(installed) => installed.with_file_name(TUI_PROGRAM),
        Err(error) => return format!("cannot reopen: {}: {error}", torlek.display()),
    };
    let error = std::process::Command::new(&installed)
        .args(std::env::args_os().skip(1))
        .exec();
    format!("cannot reopen: {}: {error}", installed.display())
}

async fn run(
    terminal: &mut ratatui::DefaultTerminal,
    settings: Column,
    state_home: Option<PathBuf>,
) -> Result<Ended, String> {
    let Column {
        socket,
        profile,
        torlek,
        is_bell_on,
    } = settings;
    let (inputs, mut received) = mpsc::channel::<Input>(256);
    let reader = inputs.clone();
    std::thread::spawn(move || read_keys(&reader));
    let torlek = InstalledTorlek {
        program: torlek,
        profile: profile.clone(),
        state_home,
    };
    let polled = torlek.clone();
    let poll_answers = inputs.clone();
    std::thread::spawn(move || poll_installed(&polled, &poll_answers));
    let upgrade_answers = inputs.clone();
    let (requests, pending) = mpsc::unbounded_channel::<Sent>();
    let (feed_events, mut feed) = mpsc::channel::<FeedEvent>(1);
    tokio::spawn(follow_feed(socket.clone(), feed_events));
    tokio::spawn(serve(socket, pending, inputs));
    let mut app = App::for_profile(profile)
        .with_attention_bell(is_bell_on)
        .with_release(env!("CARGO_PKG_VERSION"));
    // A refresh is sent only once the last one is answered, so a slow daemon gets no pile.
    let mut unanswered_refreshes = 0_usize;
    let mut refresh = tokio::time::interval(REFRESH);
    send(&requests, app.fit_command(), false)?;
    loop {
        // One clock reading for the frame and its deadline: a grace that ends in between
        // would otherwise leave its hint on screen with nothing armed to remove it.
        let now = Instant::now();
        let size = terminal
            .size()
            .map_err(|error| format!("cannot read the terminal's size: {error}"))?;
        app.set_screen(size.width, size.height);
        terminal
            .draw(|frame| draw(&app, frame, now))
            .map_err(|error| format!("cannot draw: {error}"))?;
        tokio::select! {
            _ = refresh.tick(), if unanswered_refreshes == 0 => {
                // This refresh asks for everything a moved stamp would.
                app.changed_view_commands();
                for command in App::refresh_commands().into_iter().chain(app.view_refresh_commands()) {
                    unanswered_refreshes += 1;
                    send(&requests, command, true)?;
                }
            }
            // The one redraw nothing else wakes: the pane's grace hint going away.
            () = sleep_until(app.pane().grace_ends_at(now)) => {}
            event = feed.recv() => match event {
                None => return Err("the change feed task stopped".to_owned()),
                Some(event) => {
                    follow(&mut app, event);
                    ask_for_changed_views(&mut app, &requests, &mut unanswered_refreshes)?;
                }
            },
            input = received.recv() => match input {
                None => return Err("the key reader stopped".to_owned()),
                Some(Input::Resized) => send(&requests, app.fit_command(), false)?,
                Some(Input::Installed(answer)) => app.installed_answered(answer),
                Some(Input::UpgradeStarted(answer)) => {
                    if let Err(problem) = &answer {
                        tracing::warn!(problem, "the upgrade did not start");
                    }
                    app.upgrade_started(answer);
                }
                Some(Input::Key(key)) => {
                    let step = app.key(key, Instant::now());
                    record_usage(&step);
                    for command in step.send {
                        send(&requests, command, false)?;
                    }
                }
                Some(Input::Answer(answered)) => {
                    let (sent, answer) = *answered;
                    if sent.is_refresh {
                        unanswered_refreshes -= 1;
                    }
                    if let Some(command) = app.answer(&sent.command, answer, Instant::now()) {
                        send(&requests, command, false)?;
                    }
                    ask_for_changed_views(&mut app, &requests, &mut unanswered_refreshes)?;
                }
            },
        }
        if app.take_bell() {
            ring_bell();
        }
        if let Some(release) = app.take_upgrade() {
            tracing::info!(release, "starting the upgrade");
            let torlek = torlek.clone();
            let answers = upgrade_answers.clone();
            std::thread::spawn(move || {
                let started = torlek.answer(&["upgrade", &release]).map(drop);
                // Gone only when the TUI stops, and the upgrade goes on without it.
                let _ = answers.blocking_send(Input::UpgradeStarted(started));
            });
        }
        if app.take_reopen() {
            return Ok(Ended::Reopen);
        }
    }
}

/// Asks the installed `torlek` what is installed and what is newer, again at every refresh,
/// on a thread of its own: the answer may wait 3 seconds for the release list, and neither
/// drawing nor input waits with it (#1497).
fn poll_installed(torlek: &InstalledTorlek, inputs: &mpsc::Sender<Input>) {
    let mut logged_problem = None;
    loop {
        let answer = torlek.answer(&["update", "status"]);
        if let Err(problem) = &answer
            && logged_problem.as_ref() != Some(problem)
        {
            tracing::warn!(problem, "cannot ask the installed torlek");
            logged_problem = Some(problem.clone());
        }
        if inputs.blocking_send(Input::Installed(answer)).is_err() {
            return;
        }
        std::thread::sleep(REFRESH);
    }
}

/// The installed `torlek`, which an install replaces, run for this TUI's profile.
#[derive(Clone)]
struct InstalledTorlek {
    program: PathBuf,
    profile: String,
    /// Makes it use the `update.json` and `upgrade.json` the owner's own `torlek` does: this
    /// pane has the daemon's environment, not their shell's.
    state_home: Option<PathBuf>,
}

impl InstalledTorlek {
    /// Runs it with `words` to its end; what it printed, or why it failed.
    fn answer(&self, words: &[&str]) -> Result<String, String> {
        let mut command = std::process::Command::new(&self.program);
        command
            .args(["--profile", &self.profile])
            .args(words)
            .stdin(Stdio::null());
        if let Some(state_home) = &self.state_home {
            command.env("XDG_STATE_HOME", state_home);
        }
        let shown = format!("{} {}", self.program.display(), words.join(" "));
        let output = command
            .output()
            .map_err(|error| format!("cannot run {}: {error}", self.program.display()))?;
        if !output.status.success() {
            return Err(format!(
                "`{shown}` failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        String::from_utf8(output.stdout).map_err(|_| format!("`{shown}` answered no UTF-8"))
    }
}

/// The terminal bell: works over SSH and inside tmux, where `bell-action` decides what the
/// owner's terminal does with it. A terminal that cannot ring loses nothing: every cue is on
/// the screen too.
fn ring_bell() {
    let mut terminal = std::io::stdout();
    if let Err(error) = terminal.write_all(b"\x07").and_then(|()| terminal.flush()) {
        tracing::warn!(%error, "cannot ring the terminal bell");
    }
}

/// Sleeps until `deadline`; forever when there is none.
async fn sleep_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

/// Asks again for the views whose stamp moved, once no refresh is waiting for its answer: a
/// slow daemon gets one request per moved area however many batches came meanwhile, and the
/// areas that moved stay pending until then.
fn ask_for_changed_views(
    app: &mut App,
    requests: &mpsc::UnboundedSender<Sent>,
    unanswered_refreshes: &mut usize,
) -> Result<(), String> {
    if *unanswered_refreshes > 0 {
        return Ok(());
    }
    for command in app.changed_view_commands() {
        *unanswered_refreshes += 1;
        send(requests, command, true)?;
    }
    Ok(())
}

fn follow(app: &mut App, event: FeedEvent) {
    match event {
        FeedEvent::Batch { batch, applied } => {
            // The feed task waits on this answer; it is gone only when the TUI stops.
            let _ = applied.send(app.apply_changes(&batch));
        }
        FeedEvent::Lost(problem) => app.feed_lost(problem),
    }
}

fn send(
    requests: &mpsc::UnboundedSender<Sent>,
    command: Command,
    is_refresh: bool,
) -> Result<(), String> {
    requests
        .send(Sent {
            command,
            is_refresh,
        })
        .map_err(|_| "the request task stopped".to_owned())
}

/// Reads key presses only: WSL and Windows terminals also report releases (report 05).
fn read_keys(inputs: &mpsc::Sender<Input>) {
    loop {
        let input = match event::read() {
            Ok(Event::Key(press)) if press.kind == KeyEventKind::Press => {
                match key_of(press.code) {
                    Some(key) => Input::Key(key),
                    None => continue,
                }
            }
            Ok(Event::Resize(..)) => Input::Resized,
            Ok(_) => continue,
            Err(error) => {
                tracing::error!(%error, "cannot read the terminal");
                return;
            }
        };
        if inputs.blocking_send(input).is_err() {
            return;
        }
    }
}

fn key_of(code: KeyCode) -> Option<Key> {
    Some(match code {
        KeyCode::Char(character) => Key::Char(character),
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => Key::BackTab,
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::Backspace => Key::Backspace,
        _ => return None,
    })
}

/// Sends each command on one shared connection, opening it again after it was lost; each
/// request runs in its own task so a slow one holds up nothing.
async fn serve(
    socket: PathBuf,
    mut pending: mpsc::UnboundedReceiver<Sent>,
    answers: mpsc::Sender<Input>,
) {
    let connection: Arc<Mutex<Option<Arc<Connection>>>> = Arc::default();
    while let Some(sent) = pending.recv().await {
        let open = connection.lock().expect("never poisoned").clone();
        let open = match open {
            Some(open) => open,
            None => match Connection::open(&socket, CONNECT_DEADLINE).await {
                Ok(opened) => {
                    let opened = Arc::new(opened);
                    *connection.lock().expect("never poisoned") = Some(Arc::clone(&opened));
                    opened
                }
                Err(error) => {
                    // Everything already waiting fails with it, rather than each waiting
                    // out its own connect deadline in turn.
                    let problem = describe(&error);
                    let mut failed = vec![sent];
                    while let Ok(waiting) = pending.try_recv() {
                        failed.push(waiting);
                    }
                    for sent in failed {
                        let answer = Input::Answer(Box::new((sent, Err(problem.clone()))));
                        let _ = answers.send(answer).await;
                    }
                    continue;
                }
            },
        };
        let answers = answers.clone();
        let connection = Arc::clone(&connection);
        tokio::spawn(async move {
            let answer = open.request(sent.command.clone(), REQUEST_DEADLINE).await;
            if let Err(ClientError::Closed(reason)) = &answer {
                tracing::warn!(?reason, "lost the daemon connection");
                let mut current = connection.lock().expect("never poisoned");
                // Only this one: another request may have opened a new connection since.
                if current
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &open))
                {
                    current.take();
                }
            }
            let _ = answers
                .send(Input::Answer(Box::new((
                    sent,
                    answer.map_err(|error| describe(&error)),
                ))))
                .await;
        });
    }
}

fn describe(error: &ClientError) -> String {
    match error {
        ClientError::Daemon(error) => format!("{}: {}", error.code.as_str(), error.message),
        error => error.to_string(),
    }
}
