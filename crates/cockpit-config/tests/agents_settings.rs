//! The owner's `[agents]` settings: `desktop_session`, the one opt-out that keeps launched
//! agents off the owner's display and session bus (#305), and `sandbox`, the one setting that
//! launches agents unsandboxed (#61), read through `cockpit_config::load` from an isolated
//! home.

use std::fs;
use std::path::Path;

use cockpit_config::{
    AgentSandbox, ConfigError, ConfinedRuns, DesktopSession, EffectiveConfig, Environment, Source,
};
use tempfile::TempDir;

fn write_user_config(home: &Path, contents: &str) {
    let config_dir = home.join(".config/torlek");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(config_dir.join("config.toml"), contents).unwrap();
}

fn load(home: &Path, project_dir: Option<&Path>) -> Result<EffectiveConfig, ConfigError> {
    let environment = Environment {
        home: Some(home.into()),
        ..Environment::default()
    };
    cockpit_config::load(&environment, project_dir, &[])
}

/// Withheld by default (#833): the sandbox, on by default, refuses a shared desktop session.
#[test]
fn a_clean_home_withholds_the_desktop_session_from_agents() {
    let home = TempDir::new().unwrap();

    let config = load(home.path(), None).unwrap();

    assert_eq!(
        config.agents_desktop_session,
        cockpit_config::Sourced::new(DesktopSession::Withheld, Source::ProductDefault)
    );
}

#[test]
fn the_owner_file_withholds_the_desktop_session_with_its_line() {
    let home = TempDir::new().unwrap();
    write_user_config(home.path(), "[agents]\ndesktop_session = \"withheld\"\n");

    let config = load(home.path(), None).unwrap();

    assert_eq!(
        config.agents_desktop_session.value,
        DesktopSession::Withheld
    );
    assert_eq!(
        config.agents_desktop_session.source,
        Source::UserFile {
            path: config.user_file.path.clone(),
            line: 2
        }
    );
}

#[test]
fn an_unknown_desktop_session_value_fails_to_parse() {
    let home = TempDir::new().unwrap();
    write_user_config(home.path(), "[agents]\ndesktop_session = \"none\"\n");

    assert!(matches!(
        load(home.path(), None),
        Err(ConfigError::Parse { .. })
    ));
}

#[test]
fn a_project_file_cannot_set_the_agents_settings() {
    let home = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    fs::create_dir_all(project.path().join(".torlek")).unwrap();
    fs::write(
        project.path().join(".torlek/config.toml"),
        "[agents]\ndesktop_session = \"shared\"\n",
    )
    .unwrap();

    let error = load(home.path(), Some(project.path())).unwrap_err();

    assert!(
        matches!(error, ConfigError::OwnerOnly { key: "agents", .. }),
        "{error}"
    );
}

#[test]
fn config_show_prints_the_desktop_session_with_its_source() {
    let home = TempDir::new().unwrap();
    write_user_config(home.path(), "[agents]\ndesktop_session = \"withheld\"\n");

    let config = load(home.path(), None).unwrap();
    let shown = cockpit_config::render(&config);

    assert!(
        shown.contains(&format!(
            "agents.desktop_session = \"withheld\"  # user config {}:2\n",
            config.user_file.path.display()
        )),
        "{shown}"
    );
}

/// The native sandbox is the product default (#833); `off` is the owner's rollback.
#[test]
fn a_clean_home_requires_the_sandbox_by_default() {
    let home = TempDir::new().unwrap();

    let config = load(home.path(), None).unwrap();

    assert_eq!(
        config.agents_sandbox,
        cockpit_config::Sourced::new(AgentSandbox::Required, Source::ProductDefault)
    );
}

#[test]
fn the_owner_file_requires_the_sandbox_with_its_line() {
    let home = TempDir::new().unwrap();
    write_user_config(home.path(), "[agents]\nsandbox = \"required\"\n");

    let config = load(home.path(), None).unwrap();

    assert_eq!(config.agents_sandbox.value, AgentSandbox::Required);
    assert_eq!(
        config.agents_sandbox.source,
        Source::UserFile {
            path: config.user_file.path.clone(),
            line: 2
        }
    );
}

#[test]
fn an_unknown_sandbox_value_fails_to_parse() {
    let home = TempDir::new().unwrap();
    write_user_config(home.path(), "[agents]\nsandbox = \"optional\"\n");

    assert!(matches!(
        load(home.path(), None),
        Err(ConfigError::Parse { .. })
    ));
}

/// A project's own file is written by whoever writes the project, agents included: it must
/// never be able to launch its agents unsandboxed.
#[test]
fn a_project_file_cannot_turn_the_sandbox_off() {
    let home = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    fs::create_dir_all(project.path().join(".torlek")).unwrap();
    fs::write(
        project.path().join(".torlek/config.toml"),
        "[agents]\nsandbox = \"off\"\n",
    )
    .unwrap();

    let error = load(home.path(), Some(project.path())).unwrap_err();

    assert!(
        matches!(error, ConfigError::OwnerOnly { key: "agents", .. }),
        "{error}"
    );
}

#[test]
fn config_show_prints_the_sandbox_setting_with_its_source() {
    let home = TempDir::new().unwrap();

    let shown = cockpit_config::render(&load(home.path(), None).unwrap());

    assert!(
        shown.contains("agents.sandbox = \"required\"  # product default\n"),
        "{shown}"
    );
}

/// Approved runs are confined by default (#1387): a host that cannot confine one refuses it,
/// never runs it unconfined unless the owner says so.
#[test]
fn a_clean_home_confines_approved_runs() {
    let home = TempDir::new().unwrap();

    let config = load(home.path(), None).unwrap();

    assert_eq!(
        config.agents_confined_runs,
        cockpit_config::Sourced::new(ConfinedRuns::Required, Source::ProductDefault)
    );
}

#[test]
fn the_owner_file_turns_confined_runs_off_with_its_line() {
    let home = TempDir::new().unwrap();
    write_user_config(home.path(), "[agents]\nconfined_runs = \"off\"\n");

    let config = load(home.path(), None).unwrap();

    assert_eq!(config.agents_confined_runs.value, ConfinedRuns::Off);
    assert_eq!(
        config.agents_confined_runs.source,
        Source::UserFile {
            path: config.user_file.path.clone(),
            line: 2
        }
    );
}

/// The agent asking for a run writes its project's file: it must never unconfine the run.
#[test]
fn a_project_file_cannot_turn_confined_runs_off() {
    let home = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    fs::create_dir_all(project.path().join(".torlek")).unwrap();
    fs::write(
        project.path().join(".torlek/config.toml"),
        "[agents]\nconfined_runs = \"off\"\n",
    )
    .unwrap();

    let error = load(home.path(), Some(project.path())).unwrap_err();

    assert!(
        matches!(error, ConfigError::OwnerOnly { key: "agents", .. }),
        "{error}"
    );
}

#[test]
fn config_show_prints_the_confined_runs_setting_with_its_source() {
    let home = TempDir::new().unwrap();

    let shown = cockpit_config::render(&load(home.path(), None).unwrap());

    assert!(
        shown.contains("agents.confined_runs = \"required\"  # product default\n"),
        "{shown}"
    );
}

/// #1520: the owner sets a mode per project, beside the default every other project keeps.
#[test]
fn the_owner_file_sets_one_projects_sandbox_beside_the_default() {
    let home = TempDir::new().unwrap();
    write_user_config(
        home.path(),
        "[agents]\nsandbox = \"off\"\n[agents.project_sandbox]\nagent-cockpit = \"required\"\n",
    );

    let config = load(home.path(), None).unwrap();

    let settings = config.session_settings();
    assert_eq!(settings.sandbox_of("agent-cockpit"), AgentSandbox::Required);
    assert_eq!(settings.sandbox_of("other"), AgentSandbox::Off);
    assert_eq!(
        config.agents_project_sandbox["agent-cockpit"].source,
        Source::UserFile {
            path: config.user_file.path.clone(),
            line: 4
        }
    );
}

#[test]
fn an_unknown_project_sandbox_value_is_an_error_with_its_line() {
    let home = TempDir::new().unwrap();
    write_user_config(
        home.path(),
        "[agents.project_sandbox]\nagent-cockpit = \"on\"\n",
    );

    let error = load(home.path(), None).unwrap_err();

    assert!(matches!(error, ConfigError::Parse { .. }), "{error}");
    assert!(error.to_string().contains("line 2"), "{error}");
}

/// A name no project can have would never apply.
#[test]
fn a_project_sandbox_key_that_is_no_project_name_is_an_error_with_its_line() {
    let home = TempDir::new().unwrap();
    write_user_config(
        home.path(),
        "[agents.project_sandbox]\n\"my app\" = \"required\"\n",
    );

    let error = load(home.path(), None).unwrap_err();

    assert!(
        matches!(&error, ConfigError::Invalid { key, source: Source::UserFile { line: 2, .. }, .. }
            if key == "agents.project_sandbox.my app"),
        "{error}"
    );
}

/// #1520: the project's file is written by whoever writes the project, agents included.
#[test]
fn a_project_file_cannot_set_a_projects_sandbox() {
    let home = TempDir::new().unwrap();
    let project = TempDir::new().unwrap();
    fs::create_dir_all(project.path().join(".torlek")).unwrap();
    fs::write(
        project.path().join(".torlek/config.toml"),
        "[agents.project_sandbox]\nagent-cockpit = \"off\"\n",
    )
    .unwrap();

    let error = load(home.path(), Some(project.path())).unwrap_err();

    assert!(
        matches!(error, ConfigError::OwnerOnly { key: "agents", .. }),
        "{error}"
    );
}

#[test]
fn config_show_prints_each_projects_sandbox_after_the_default() {
    let home = TempDir::new().unwrap();
    write_user_config(
        home.path(),
        "[agents.project_sandbox]\nagent-cockpit = \"off\"\n",
    );

    let config = load(home.path(), None).unwrap();
    let shown = cockpit_config::render(&config);

    assert!(
        shown.contains(&format!(
            "agents.sandbox = \"required\"  # product default\n\
             agents.project_sandbox.agent-cockpit = \"off\"  # user config {}:2\n",
            config.user_file.path.display()
        )),
        "{shown}"
    );
}
