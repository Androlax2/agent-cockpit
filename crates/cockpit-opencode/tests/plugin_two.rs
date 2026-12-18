//! The plugin folder as OpenCode 2 loads it (#1492), run by Node.js: what it adds to
//! OpenCode 2's events, whose sessions it drops, and where it stays silent. Node.js must be
//! on `PATH`; these tests fail without it rather than pass unrun.

mod common;

use std::process::Command;

use cockpit_opencode::PLUGIN_FILES;
use serde_json::{Value, json};

const PORT: &str = "41731";

/// Loads the folder in a process whose words are `server_words`, hands it `events`, then
/// asks each model hook for its system prompt. What the bridge received, and what the
/// driver printed: the hooks' names and system prompts.
fn run_plugin(events: &[Value], server_words: &[&str]) -> (Vec<Value>, Value) {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in PLUGIN_FILES {
        std::fs::write(dir.path().join(name), source).unwrap();
    }
    std::fs::write(dir.path().join("package.json"), r#"{"type":"module"}"#).unwrap();
    std::fs::write(dir.path().join("driver.js"), DRIVER).unwrap();
    let log = dir.path().join("bridge.log");
    let bridge = common::script(dir.path(), "bridge", "cat >> \"$LOG\"; echo >> \"$LOG\"");
    let cockpit = common::script(dir.path(), "cockpit", "echo 'the brief'");

    let output = Command::new("node")
        .arg(dir.path().join("driver.js"))
        .args(server_words)
        .env("EVENTS", json!(events).to_string())
        .env("LOG", &log)
        .env("TORLEK_OPENCODE_BRIDGE", bridge)
        .env("TORLEK_OPENCODE_COCKPIT", cockpit)
        .env("TORLEK_OPENCODE_PORT", PORT)
        .output()
        .unwrap_or_else(|error| panic!("the plugin tests need Node.js on PATH: {error}"));

    assert!(output.status.success(), "{output:?}");
    let received = std::fs::read_to_string(&log).unwrap_or_default();
    (
        received
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        serde_json::from_slice(&output.stdout).unwrap(),
    )
}

/// Node.js ends once the last bridge has, since the event stream ends with the events.
const DRIVER: &str = r#"
import plugin from "./index.js"
const hooks = {}
const events = JSON.parse(process.env.EVENTS)
await plugin.setup({
  session: { hook: async (name, callback) => { hooks[name] = callback } },
  event: { subscribe: async function* () { yield* events } },
})
const prompts = {}
for (const [name, callback] of Object.entries(hooks)) {
  const request = { system: [] }
  await callback(request)
  prompts[name] = request.system
}
console.log(JSON.stringify(prompts))
"#;

fn event(event_type: &str, data: Value) -> Value {
    json!({ "id": "evt_1", "type": event_type, "data": data })
}

fn serving() -> [&'static str; 6] {
    [
        "serve",
        "--stdio",
        "--hostname",
        "127.0.0.1",
        "--port",
        PORT,
    ]
}

#[test]
fn the_end_of_a_tool_and_of_a_turn_carry_what_earlier_events_said() {
    let tokens = json!({ "input": 100, "output": 7, "cache": { "read": 5, "write": 0 } });
    let events = [
        event(
            "session.tool.input.started",
            json!({ "sessionID": "ses_1", "id": "call_1", "name": "read" }),
        ),
        event(
            "session.tool.success",
            json!({ "sessionID": "ses_1", "id": "call_1" }),
        ),
        event(
            "session.step.ended",
            json!({ "sessionID": "ses_1", "tokens": tokens }),
        ),
        event(
            "session.execution.succeeded",
            json!({ "sessionID": "ses_1" }),
        ),
    ];

    let (received, _) = run_plugin(&events, &serving());

    assert_eq!(
        received,
        [
            event(
                "session.tool.success",
                json!({ "sessionID": "ses_1", "id": "call_1", "name": "read" })
            ),
            event(
                "session.execution.succeeded",
                json!({ "sessionID": "ses_1", "tokens": tokens })
            ),
        ]
    );
}

#[test]
fn only_the_dialogs_of_a_subagent_are_forwarded_under_its_root_session() {
    let events = [
        event(
            "session.created",
            json!({ "sessionID": "ses_child", "parentID": "ses_root" }),
        ),
        event(
            "session.execution.started",
            json!({ "sessionID": "ses_child" }),
        ),
        event(
            "form.created",
            json!({ "form": { "id": "frm_1", "sessionID": "ses_child" } }),
        ),
        event(
            "session.execution.succeeded",
            json!({ "sessionID": "ses_child" }),
        ),
    ];

    let (received, _) = run_plugin(&events, &serving());

    assert_eq!(received.len(), 1, "{received:?}");
    assert_eq!(received[0]["type"], "form.created");
    assert_eq!(received[0]["properties"]["sessionID"], "ses_root");
}

#[test]
fn a_turn_without_a_model_call_carries_no_earlier_tokens() {
    let step = event(
        "session.step.ended",
        json!({ "sessionID": "ses_1", "tokens": { "input": 150_000 } }),
    );
    let of_session = |event_type: &str| event(event_type, json!({ "sessionID": "ses_1" }));
    let started = of_session("session.execution.started");
    let succeeded = of_session("session.execution.succeeded");
    let after_an_interrupt = [
        started.clone(),
        step.clone(),
        of_session("session.execution.interrupted"),
        started.clone(),
        succeeded.clone(),
    ];
    let after_a_compaction = [
        started,
        step,
        of_session("session.compaction.ended"),
        succeeded.clone(),
    ];

    for events in [&after_an_interrupt[..], &after_a_compaction] {
        let (received, _) = run_plugin(events, &serving());

        assert_eq!(received.last(), Some(&succeeded));
    }
}

/// During a turn the tool that asked ends next, and the agent works on.
#[test]
fn the_end_of_a_form_is_forwarded_only_between_turns() {
    let replied = event(
        "form.replied",
        json!({ "id": "frm_1", "sessionID": "global", "answer": {} }),
    );
    let started = event("session.execution.started", json!({ "sessionID": "ses_1" }));

    let (between, _) = run_plugin(std::slice::from_ref(&replied), &serving());
    let (during, _) = run_plugin(&[started.clone(), replied.clone()], &serving());

    assert_eq!(between, [replied]);
    assert_eq!(during, [started]);
}

#[test]
fn the_brief_joins_the_system_prompt_of_the_agent_and_of_a_compaction() {
    let (_, prompts) = run_plugin(&[], &serving());

    let brief = json!([{ "type": "text", "text": "the brief" }]);
    assert_eq!(prompts, json!({ "context": brief, "compaction": brief }));
}

/// An `opencode` a tool starts inherits the launch's variables, not its port.
#[test]
fn it_stays_silent_in_a_server_of_another_launch() {
    let started = [event(
        "session.execution.started",
        json!({ "sessionID": "ses_1" }),
    )];

    for words in [&["run", "hello"][..], &["serve", "--port", "1"]] {
        let (received, prompts) = run_plugin(&started, words);

        assert!(received.is_empty(), "{words:?}: {received:?}");
        assert_eq!(prompts, json!({}), "{words:?}");
    }
}
