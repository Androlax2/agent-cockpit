//! The runtime probe of an OpenCode version not on the tested list, against a fake `opencode`
//! (#732).

mod common;

use cockpit_opencode::{
    COMPACTION_RESERVED_SETTING, LAUNCH_FLAGS, OPENCODE_VARIABLES, OpenCode, probe,
};
use cockpit_provider_api::{Availability, Capability, Provider};

const NEW_VERSION: &str = "1.99.0";

/// An `opencode` whose `--help` (on standard error, as OpenCode prints it) documents
/// `LAUNCH_FLAGS` less `without_flags`, and whose file holds `OPENCODE_VARIABLES` and the
/// compaction reserve setting's name less `without_variables`.
fn fake_opencode(
    dir: &std::path::Path,
    without_flags: &[&str],
    without_variables: &[&str],
) -> std::path::PathBuf {
    let help: String = LAUNCH_FLAGS
        .into_iter()
        .filter(|flag| !without_flags.contains(flag))
        .map(|flag| format!("  {flag} <value>  x\\n"))
        .collect();
    let variables: Vec<&str> = OPENCODE_VARIABLES
        .into_iter()
        .chain([COMPACTION_RESERVED_SETTING])
        .filter(|name| !without_variables.contains(name))
        .collect();
    common::script(
        dir,
        "opencode",
        &format!(
            "printf '{help}  --brand-new-flag  y\\n' >&2\n# {}",
            variables.join(" ")
        ),
    )
}

fn adapter(program: std::path::PathBuf, found: cockpit_provider_api::Probe) -> OpenCode {
    OpenCode::new(
        program,
        Some(NEW_VERSION.to_owned()),
        Some(common::bridge()),
    )
    .with_probe(found)
}

#[test]
fn a_harness_with_every_requirement_and_an_extra_flag_passes() {
    let dir = tempfile::tempdir().unwrap();
    let program = fake_opencode(dir.path(), &[], &[]);

    let found = probe(&program, NEW_VERSION).unwrap();

    assert!(found.is_clean(), "{}", found.summary());
    let capabilities = adapter(program, found).capabilities();
    for (capability, _) in capabilities.reported() {
        assert_eq!(
            capabilities.availability(capability),
            Availability::Probed {
                version: NEW_VERSION.to_owned()
            },
            "{capability:?}"
        );
    }
}

#[test]
fn a_harness_missing_a_flag_reports_every_capability_unavailable_and_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let program = fake_opencode(dir.path(), &["--session"], &[]);

    let found = probe(&program, NEW_VERSION).unwrap();

    assert!(found.summary().contains("--session"), "{}", found.summary());
    let capabilities = adapter(program, found).capabilities();
    assert_eq!(
        capabilities.availability(Capability::Resume),
        Availability::Unavailable
    );
}

#[test]
fn a_variable_the_program_no_longer_reads_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let lost = OPENCODE_VARIABLES[0];
    let program = fake_opencode(dir.path(), &[], &[lost]);

    let found = probe(&program, NEW_VERSION).unwrap();

    assert!(found.summary().contains(lost), "{}", found.summary());
}

#[test]
fn a_harness_without_the_compaction_reserved_setting_refuses_a_threshold_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    let program = fake_opencode(dir.path(), &[], &[COMPACTION_RESERVED_SETTING]);
    let found = probe(&program, NEW_VERSION).unwrap();
    let opencode = adapter(program, found);

    let capabilities = opencode.capabilities();
    assert_eq!(
        capabilities.availability(Capability::CompactionThreshold),
        Availability::Unavailable
    );
    assert_eq!(
        capabilities.availability(Capability::Resume),
        Availability::Probed {
            version: NEW_VERSION.to_owned()
        }
    );
    let refusal = opencode
        .launch(&cockpit_provider_api::LaunchRequest {
            working_dir: dir.path(),
            session_dir: dir.path(),
            conversation: &cockpit_provider_api::Conversation::New,
            first_message: None,
            effort: None,
            model: None,
            remote_control: false,
            compaction_threshold: Some("20000"),
            inherited_trust: None,
        })
        .unwrap_err();
    assert_eq!(
        refusal.reason,
        "it does not report the `compaction-threshold` capability: setting \
         `compaction.reserved` in the opencode program is missing in 1.99.0"
    );
}

#[test]
fn a_harness_that_cannot_be_asked_is_an_error_not_a_failed_probe() {
    let error = probe(std::path::Path::new("/nonexistent/opencode"), NEW_VERSION).unwrap_err();

    assert!(error.reason.contains("/nonexistent/opencode"), "{error}");
}

/// A 2.x whose help is what OpenCode 2.2.5 printed, less the lines holding `without`.
fn fake_opencode_two(dir: &std::path::Path, without: &str) -> std::path::PathBuf {
    for name in ["help.txt", "serve-help.txt"] {
        let help = common::fixture_two(name);
        let kept: Vec<&str> = help
            .lines()
            .filter(|line| without.is_empty() || !line.contains(without))
            .collect();
        std::fs::write(dir.join(name), kept.join("\n")).unwrap();
    }
    common::script(
        dir,
        "opencode",
        &format!(
            "cd '{}'\n[ \"$1\" = serve ] && cat serve-help.txt || cat help.txt\n\
             # OPENCODE_PASSWORD OPENCODE_CONFIG_CONTENT compaction.buffer",
            dir.display()
        ),
    )
}

#[test]
fn opencode_2s_help_has_every_requirement() {
    let dir = tempfile::tempdir().unwrap();
    let program = fake_opencode_two(dir.path(), "");

    let found = probe(&program, "2.3.0").unwrap();

    assert!(found.is_clean(), "{}", found.summary());
}

#[test]
fn a_flag_opencode_2s_server_lost_is_named_with_its_command() {
    let dir = tempfile::tempdir().unwrap();
    let program = fake_opencode_two(dir.path(), "--stdio");

    let found = probe(&program, "2.3.0").unwrap();

    assert!(
        found
            .summary()
            .contains("flag --stdio in `opencode serve --help`"),
        "{}",
        found.summary()
    );
}
