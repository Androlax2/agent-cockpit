//! The words a launch gives OpenCode 2 (#1492): the session launcher, its private server and
//! the terminal UI's own arguments.

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use cockpit_opencode::{
    CONFORMANCE_VERSION_TWO, Generation, OpenCode, PLUGIN_VARIABLES, SERVER_HOSTNAME, Server,
};
use cockpit_provider_api::{Conversation, ConversationId, LaunchCommand, LaunchRequest, Provider};
use serde_json::{Value, json};

const SESSION: &str = "ses_1c4f2e8a3ffeJ7qkR2mWbXzD0v";

fn opencode() -> OpenCode {
    OpenCode::new(
        PathBuf::from("/usr/bin/opencode"),
        Some(CONFORMANCE_VERSION_TWO.to_owned()),
        Some(common::bridge()),
    )
}

fn launch(
    opencode: &OpenCode,
    conversation: &Conversation,
    message: Option<&str>,
) -> LaunchCommand {
    opencode
        .launch(&LaunchRequest {
            working_dir: Path::new("/work"),
            session_dir: Path::new("/run/cockpit/sessions/s-1"),
            conversation,
            first_message: message,
            effort: None,
            model: None,
            remote_control: false,
            compaction_threshold: None,
            inherited_trust: None,
        })
        .unwrap()
}

fn words(launch: &LaunchCommand) -> Vec<&str> {
    launch
        .arguments
        .iter()
        .map(|argument| argument.to_str().unwrap())
        .collect()
}

fn inline_config(opencode: &OpenCode, owner: &Value, threshold: Option<&str>) -> Value {
    let config = opencode
        .inline_config(Some(OsStr::new(&owner.to_string())), threshold)
        .unwrap();
    serde_json::from_str(&config).unwrap()
}

#[test]
fn a_session_runs_the_launcher_with_its_own_loopback_server() {
    let launch = launch(&opencode(), &Conversation::New, None);
    let words = words(&launch);

    assert_eq!(launch.program, common::bridge().bridge_program);
    assert_eq!(
        words[..6],
        [
            "session",
            "--opencode",
            "/usr/bin/opencode",
            "--log",
            "/run/cockpit/sessions/s-1/opencode-server.log",
            "--port"
        ]
    );
    assert_eq!(words[7..], ["--hostname", SERVER_HOSTNAME]);
    assert_eq!(launch.conversation, None);
}

#[test]
fn the_server_is_read_back_with_its_port_and_a_password_of_this_launch() {
    let opencode = opencode();
    let first = launch(&opencode, &Conversation::New, None);
    let second = launch(&opencode, &Conversation::New, None);
    let password = common::variable(&first, "OPENCODE_PASSWORD").unwrap();

    assert_eq!(password.len(), 32);
    assert_ne!(
        Some(password),
        common::variable(&second, "OPENCODE_PASSWORD")
    );
    assert_eq!(
        Server::from_launch(&first),
        Some(Server::new(
            Generation::Two,
            words(&first)[6].parse().unwrap(),
            password.to_owned()
        ))
    );
    assert_eq!(
        common::variable(&first, PLUGIN_VARIABLES[2]),
        Some(words(&first)[6])
    );
}

#[test]
fn the_conversation_and_the_message_go_to_the_terminal_ui() {
    let resumed = Conversation::Resume(ConversationId::new(SESSION).unwrap());

    let launch = launch(&opencode(), &resumed, Some("--fix the parser"));

    assert_eq!(
        words(&launch)[9..],
        ["--session", SESSION, "--prompt=--fix the parser"]
    );
}

/// Without the flag OpenCode 2 joins the background service every other OpenCode shares.
#[test]
fn without_the_bridge_opencode_runs_its_own_private_server() {
    let opencode = OpenCode::new(
        PathBuf::from("/usr/bin/opencode"),
        Some(CONFORMANCE_VERSION_TWO.to_owned()),
        None,
    );

    let launch = launch(&opencode, &Conversation::New, None);

    assert_eq!(launch.program, Path::new("/usr/bin/opencode"));
    assert_eq!(words(&launch), ["--standalone"]);
    assert_eq!(Server::from_launch(&launch), None);
}

#[test]
fn the_inline_configuration_joins_the_owners_in_opencode_2s_names() {
    let owner = json!({
        "model": "anthropic/claude-sonnet-5-5",
        "plugins": ["their-plugin"],
        "mcp": { "servers": { "theirs": { "type": "remote", "url": "https://example.invalid" } } },
        "skills": ["/their/skills"],
        "permissions": [{ "action": "skill", "resource": "*", "effect": "allow" }],
        "compaction": { "auto": true },
    });
    let opencode = opencode()
        .with_instruction_skills("/opt/bundle".into())
        .with_hidden_skills(vec!["owner-only".to_owned()]);

    let config = inline_config(&opencode, &owner, Some("20000"));

    assert_eq!(
        config,
        json!({
            "model": "anthropic/claude-sonnet-5-5",
            "plugins": ["their-plugin", "/opt/cockpit/share/opencode-plugin"],
            "mcp": { "servers": {
                "theirs": { "type": "remote", "url": "https://example.invalid" },
                "torlek": {
                    "type": "local",
                    "command": ["/opt/cockpit/bin/cockpit", "mcp"],
                    "codemode": false,
                },
            } },
            "skills": ["/their/skills", "/opt/bundle"],
            "permissions": [
                { "action": "skill", "resource": "*", "effect": "allow" },
                { "action": "skill", "resource": "owner-only", "effect": "deny" },
            ],
            "compaction": { "auto": true, "buffer": 20000 },
        })
    );
}

/// OpenCode 2 reads either form of `skills`, never both.
#[test]
fn an_owners_opencode_1_skill_paths_are_kept() {
    let opencode = opencode().with_instruction_skills("/opt/bundle".into());

    let config = inline_config(
        &opencode,
        &json!({ "skills": { "paths": ["/theirs"] } }),
        None,
    );

    assert_eq!(
        config["skills"],
        json!({ "paths": ["/theirs", "/opt/bundle"] })
    );
}

#[test]
fn an_owners_torlek_server_is_refused_in_either_form() {
    let server = json!({ "type": "local", "command": ["theirs"] });
    for owner in [
        json!({ "mcp": { "torlek": server } }),
        json!({ "mcp": { "servers": { "torlek": server } } }),
    ] {
        let error = opencode()
            .inline_config(Some(OsStr::new(&owner.to_string())), None)
            .unwrap_err();

        assert!(error.reason.contains("`torlek` MCP server"), "{error}");
    }
}
