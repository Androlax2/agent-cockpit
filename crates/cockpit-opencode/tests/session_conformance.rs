//! #1492: a whole OpenCode 2 session from its launch words: the launcher, the private
//! server, the terminal UI in a terminal and the plugin, with a local model and no account.

#[path = "common/bounded_command.rs"]
mod bounded_command;
mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Duration;

use cockpit_opencode::{Bridge, Generation, OpenCode, PLUGIN_FILES};
use cockpit_provider_api::{Conversation, LaunchRequest, Provider};
use serde_json::json;

#[test]
#[ignore = "needs an OpenCode 2 (COCKPIT_OPENCODE_PROGRAM) and Python; local model, no account"]
fn a_launched_session_runs_reports_resumes_and_stops_with_its_terminal() {
    assert!(
        std::env::var_os("OPENCODE_CONFIG_CONTENT").is_none(),
        "unset inherited OPENCODE_CONFIG_CONTENT for this isolated test"
    );
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let opencode = common::installed().canonicalize().unwrap();
    let discovered = OpenCode::discover(&opencode, None).unwrap();
    let version = discovered.version().unwrap();
    assert_eq!(Generation::of(Some(version)), Generation::Two);
    let work = root.join("work");
    let plugin_dir = root.join("plugin dir");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&plugin_dir).unwrap();
    for (name, source) in PLUGIN_FILES {
        std::fs::write(plugin_dir.join(name), source).unwrap();
    }
    let skills = root.join("skills");
    for name in ["fixture-shown", "fixture-hidden"] {
        std::fs::create_dir_all(skills.join(name)).unwrap();
        std::fs::write(
            skills.join(name).join("SKILL.md"),
            format!("---\nname: {name}\ndescription: A fixture.\n---\nNothing.\n"),
        )
        .unwrap();
    }
    let script = root.join("native_session.py");
    std::fs::write(&script, include_str!("common/native_session.py")).unwrap();
    std::fs::write(
        root.join("native_plugin.py"),
        include_str!("common/native_plugin.py"),
    )
    .unwrap();
    let recorder = root.join("record-bridge");
    let cockpit = root.join("cockpit-fixture");
    for program in [&recorder, &cockpit] {
        std::fs::copy(&script, program).unwrap();
        std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let provider = OpenCode::new(
        opencode.clone(),
        Some(version.to_owned()),
        Some(Bridge {
            plugin_dir,
            bridge_program: recorder,
            cockpit_program: cockpit,
        }),
    )
    .with_instruction_skills(skills)
    .with_hidden_skills(vec!["fixture-hidden".to_owned()]);
    let launch = provider
        .launch(&LaunchRequest {
            working_dir: &work,
            session_dir: root,
            conversation: &Conversation::New,
            first_message: Some("-READ the fixture"),
            effort: None,
            model: None,
            remote_control: false,
            compaction_threshold: Some("20000"),
            inherited_trust: None,
        })
        .unwrap();
    let config = root.join("launch.json");
    std::fs::write(&config, json!({
        "program": launch.program,
        "arguments": launch.arguments.iter().map(|v| v.to_str().unwrap()).collect::<Vec<_>>(),
        "environment": launch.environment.iter().map(|(k,v)| (k.to_str().unwrap(),v.to_str().unwrap())).collect::<std::collections::BTreeMap<_,_>>(),
        "bridge": env!("CARGO_BIN_EXE_torlek-opencode-bridge"),
        "opencode": opencode,
        "observed_version": version,
    }).to_string()).unwrap();
    let mut command = Command::new("python3");
    command
        .arg(&script)
        .arg("run")
        .arg(&config)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root.join("home"))
        .current_dir(root);
    if let Some(record) = std::env::var_os("COCKPIT_OPENCODE_CAPTURE_DIR") {
        command.env("COCKPIT_OPENCODE_CAPTURE_DIR", record);
    }

    let output = bounded_command::output(&mut command, Duration::from_secs(120)).unwrap();

    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    println!("{}", String::from_utf8_lossy(&output.stdout));
}
