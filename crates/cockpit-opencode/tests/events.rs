//! Conformance with the events pinned in `tests/fixtures/opencode-1.19.5/`, and the agent
//! channel reports they become.

mod common;

use cockpit_opencode::events::{self, FORWARDED_EVENTS};
use cockpit_provider_api::{
    CompactionMoment, CompactionPhase, CompactionTrigger, ConversationId, EventKind, TurnOutcome,
};

const SESSION: &str = "ses_1c4f2e8a3ffeJ7qkR2mWbXzD0v";

fn kind(fixture: &str) -> EventKind {
    events::normalize(&common::fixture(fixture)).unwrap().kind
}

fn report(fixture: &str) -> Option<Vec<String>> {
    events::bridge_arguments(&events::normalize(&common::fixture(fixture)).unwrap())
}

fn words(line: &str) -> Vec<String> {
    line.split(' ').map(str::to_owned).collect()
}

#[test]
fn each_pinned_event_normalizes_to_its_kind() {
    let failed = |reason: &str| EventKind::TurnEnded {
        outcome: TurnOutcome::Failed {
            reason: Some(reason.to_owned()),
        },
    };
    for (fixture, expected) in [
        (
            "session-created",
            EventKind::Started {
                conversation: Some(ConversationId::new(SESSION).unwrap()),
            },
        ),
        ("session-created-subagent", EventKind::Unknown),
        ("session-status-busy", EventKind::PromptSubmitted),
        ("session-status-retry", EventKind::Unknown),
        ("session-status-idle", EventKind::Idle),
        (
            "permission-asked",
            EventKind::NeedsYou {
                question: Some("OpenCode asks permission to bash git push origin main".to_owned()),
            },
        ),
        (
            "question-asked",
            EventKind::NeedsYou {
                question: Some("Which database should the tests use?".to_owned()),
            },
        ),
        (
            "tool-completed",
            EventKind::ToolUsed {
                tool: "bash".to_owned(),
            },
        ),
        (
            "tool-error",
            EventKind::ToolUsed {
                tool: "edit".to_owned(),
            },
        ),
        ("tool-running", EventKind::Unknown),
        (
            "message-assistant-stop",
            EventKind::TurnEnded {
                outcome: TurnOutcome::Completed,
            },
        ),
        ("message-assistant-tool-calls", EventKind::Unknown),
        ("message-assistant-aborted", EventKind::Idle),
        ("message-assistant-api-error", failed("APIError")),
        ("message-assistant-streaming", EventKind::Unknown),
        ("session-idle", EventKind::Unknown),
        (
            "session-compaction-started",
            EventKind::Compaction(CompactionMoment {
                phase: CompactionPhase::Started,
                trigger: Some(CompactionTrigger::Auto),
                tokens_before: None,
                tokens_after: None,
            }),
        ),
        (
            "session-compaction-ended",
            EventKind::Compaction(CompactionMoment {
                phase: CompactionPhase::Ended,
                trigger: Some(CompactionTrigger::Auto),
                tokens_before: Some(269_200),
                tokens_after: Some(1686),
            }),
        ),
        (
            "session-compaction-failed",
            EventKind::Compaction(CompactionMoment {
                phase: CompactionPhase::Failed,
                trigger: Some(CompactionTrigger::Manual),
                tokens_before: Some(900),
                tokens_after: None,
            }),
        ),
    ] {
        assert_eq!(kind(fixture), expected, "{fixture}");
    }
}

#[test]
fn an_event_keeps_its_raw_form_and_its_name() {
    let raw = common::fixture("session-status-retry");

    let event = events::normalize(&raw).unwrap();

    assert_eq!(event.name, "session.status");
    assert_eq!(event.raw, raw);
}

#[test]
fn each_event_reports_its_state_from_its_session() {
    for (fixture, expected) in [
        ("session-created", "agent report --state waiting"),
        (
            "session-status-busy",
            "agent report --state working --prompt",
        ),
        ("session-status-idle", "agent report --state waiting"),
        ("tool-completed", "agent report --state working"),
        (
            "message-assistant-stop",
            "agent report --state waiting --outcome completed --context-tokens 1200",
        ),
        ("message-assistant-aborted", "agent report --state waiting"),
    ] {
        let mut expected = words(expected);
        expected.extend(["--conversation".to_owned(), SESSION.to_owned()]);
        assert_eq!(report(fixture), Some(expected), "{fixture}");
    }
}

#[test]
fn a_compaction_reports_itself_and_no_state() {
    assert_eq!(
        report("session-compaction-started"),
        Some(words(&format!(
            "agent report --compaction started --compaction-trigger auto --conversation {SESSION}"
        )))
    );
    assert_eq!(
        report("session-compaction-ended"),
        Some(words(&format!(
            "agent report --compaction ended --compaction-trigger auto \
             --compaction-tokens-before 269200 --compaction-tokens-after 1686 \
             --conversation {SESSION}"
        )))
    );
    assert_eq!(
        report("session-compaction-failed"),
        Some(words(&format!(
            "agent report --compaction failed --compaction-trigger manual \
             --compaction-tokens-before 900 --conversation {SESSION}"
        )))
    );
}

/// OpenCode 1 names an event's fields `properties`; the same compaction reads alike.
#[test]
fn a_compaction_event_in_the_properties_form_reads_alike() {
    let in_properties =
        common::fixture("session-compaction-ended").replace("\"data\"", "\"properties\"");

    assert_eq!(
        events::normalize(&in_properties).unwrap().kind,
        kind("session-compaction-ended")
    );
}

#[test]
fn a_dialog_reports_its_question() {
    let report = report("permission-asked").unwrap();

    assert_eq!(
        report,
        [
            "agent",
            "report",
            "--state",
            "waiting",
            "--dialog",
            "OpenCode asks permission to bash git push origin main",
            "--conversation",
            SESSION,
        ]
    );
}

/// #479: a turn's end reports the last model call's input, cache read and cache write tokens.
#[test]
fn a_turns_end_reports_the_context_its_message_holds() {
    let mut event: serde_json::Value =
        serde_json::from_str(&common::fixture("message-assistant-stop")).unwrap();
    event["properties"]["info"]["tokens"] = serde_json::json!({
        "input": 3, "output": 250, "reasoning": 0, "cache": { "read": 44000, "write": 1120 }
    });

    let report = events::bridge_arguments(&events::normalize(&event.to_string()).unwrap());

    let report = report.unwrap();
    assert!(
        report
            .windows(2)
            .any(|pair| pair == ["--context-tokens", "45123"]),
        "{report:?}"
    );
    assert!(
        !report.contains(&"--context-window".to_owned()),
        "{report:?}"
    );
}

/// A provider that reports no usage (all zero, as the captured loopback model does) reports
/// no context, never a context of zero tokens.
#[test]
fn a_turns_end_without_usage_reports_no_context() {
    for (case, tokens) in [
        (
            "all zero",
            serde_json::json!({
                "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 }
            }),
        ),
        (
            "no input",
            serde_json::json!({ "output": 10, "cache": { "read": 44000, "write": 0 } }),
        ),
    ] {
        let mut event: serde_json::Value =
            serde_json::from_str(&common::fixture("message-assistant-stop")).unwrap();
        event["properties"]["info"]["tokens"] = tokens;

        let report = events::bridge_arguments(&events::normalize(&event.to_string()).unwrap());

        assert!(
            !report.unwrap().contains(&"--context-tokens".to_owned()),
            "{case}: no context"
        );
    }
}

#[test]
fn an_api_error_is_a_failure_never_a_quota_stop() {
    let report = report("message-assistant-api-error").unwrap();

    assert!(report.contains(&"failed".to_owned()), "{report:?}");
    assert!(!report.contains(&"quota-stopped".to_owned()), "{report:?}");
}

#[test]
fn what_proves_no_activity_reports_nothing() {
    for fixture in [
        "session-created-subagent",
        "session-status-retry",
        "tool-running",
        "message-assistant-tool-calls",
        "message-assistant-streaming",
        "session-idle",
    ] {
        assert_eq!(report(fixture), None, "{fixture}");
    }
}

#[test]
fn a_question_the_channel_would_refuse_becomes_a_plain_one() {
    let event = serde_json::json!({
        "id": "evt_1",
        "type": "question.asked",
        "properties": {
            "sessionID": SESSION,
            "questions": [{ "question": "Run #(rm -rf ~)?" }],
        },
    });

    let report = events::bridge_arguments(&events::normalize(&event.to_string()).unwrap());

    assert_eq!(
        report.unwrap()[5],
        "OpenCode is waiting for you in its terminal"
    );
}

#[test]
fn a_long_question_is_cut_to_300_characters_on_one_line() {
    let question = format!("line one\n{}", "x".repeat(400));
    let event = serde_json::json!({
        "id": "evt_1",
        "type": "question.asked",
        "properties": { "sessionID": SESSION, "questions": [{ "question": question }] },
    });

    let report = events::bridge_arguments(&events::normalize(&event.to_string()).unwrap());
    let asked = &report.unwrap()[5];

    assert_eq!(asked.chars().count(), 300);
    assert!(asked.starts_with("line one x"));
    assert!(asked.ends_with('…'));
}

#[test]
fn an_event_without_a_valid_session_reports_without_one() {
    let event = r#"{"id":"evt_1","type":"session.status","properties":{"sessionID":"has space","status":{"type":"idle"}}}"#;

    let report = events::bridge_arguments(&events::normalize(event).unwrap()).unwrap();

    assert_eq!(report, words("agent report --state waiting"));
}

#[test]
fn an_event_that_is_not_json_or_has_no_type_is_refused() {
    for event in ["not json", "{}", r#"{"type":3}"#] {
        assert!(events::normalize(event).is_err(), "{event:?}");
    }
}

#[test]
fn every_forwarded_event_type_has_a_pinned_event() {
    let fixtures: Vec<String> = std::fs::read_dir(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/opencode-1.19.5"
    ))
    .unwrap()
    .filter_map(|entry| {
        let name = entry.unwrap().file_name().into_string().unwrap();
        name.strip_suffix(".json").map(str::to_owned)
    })
    .map(|name| events::normalize(&common::fixture(&name)).unwrap().name)
    .chain(captured_two().into_iter().map(|event| event.name))
    .chain(FORM_ENDS.map(|name| events::normalize(&common::fixture_two(name)).unwrap().name))
    .collect();

    for forwarded in FORWARDED_EVENTS {
        assert!(fixtures.iter().any(|name| name == forwarded), "{forwarded}");
    }
}

#[test]
fn the_native_capture_proves_tool_permission_completion_and_abort_semantics() {
    let capture = common::captured("events.jsonl");
    let events: Vec<_> = capture
        .lines()
        .map(|raw| events::normalize(raw).unwrap())
        .collect();
    let count = |kind: EventKind| events.iter().filter(|event| event.kind == kind).count();
    assert_eq!(
        count(EventKind::ToolUsed {
            tool: "read".to_owned()
        }),
        1
    );
    assert_eq!(
        count(EventKind::ToolUsed {
            tool: "bash".to_owned()
        }),
        1
    );
    assert_eq!(
        count(EventKind::NeedsYou {
            question: Some(
                "OpenCode asks permission to bash /usr/bin/printf cockpit-permission-fixture"
                    .to_owned()
            )
        }),
        1
    );
    assert_eq!(
        count(EventKind::TurnEnded {
            outcome: TurnOutcome::Completed
        }),
        1
    );
    assert_eq!(count(EventKind::Unknown), 0);
    let aborted: Vec<_> = events
        .iter()
        .filter(|event| event.raw.contains("MessageAbortedError"))
        .collect();
    assert_eq!(aborted.len(), 1);
    assert_eq!(aborted[0].kind, EventKind::Idle);
    assert!(!events.iter().any(|event| matches!(
        event.kind,
        EventKind::TurnEnded {
            outcome: TurnOutcome::Failed { .. }
        }
    )));
}

const FORM_ENDS: [&str; 2] = ["form.replied.json", "form.cancelled.json"];

/// Else the session would keep its question, and refuse messages, until the next turn.
#[test]
fn a_dealt_with_form_leaves_the_agent_waiting_without_a_question() {
    for name in FORM_ENDS {
        let event = events::normalize(&common::fixture_two(name)).unwrap();

        assert_eq!(event.kind, EventKind::Idle, "{name}");
    }
}

fn captured_two() -> Vec<cockpit_provider_api::ProviderEvent> {
    common::fixture_two("captured/events.jsonl")
        .lines()
        .map(|raw| events::normalize(raw).unwrap())
        .collect()
}

#[test]
fn the_opencode_2_capture_holds_each_kind_of_turn() {
    let captured = captured_two();
    let has = |kind: EventKind| captured.iter().any(|event| event.kind == kind);
    let tool = |tool: &str| EventKind::ToolUsed {
        tool: tool.to_owned(),
    };
    let asks = |question: &str| EventKind::NeedsYou {
        question: Some(question.to_owned()),
    };
    let ended = |outcome: TurnOutcome| EventKind::TurnEnded { outcome };

    for kind in [
        tool("read"),
        tool("shell"),
        tool("torlek_fixture_ping"),
        tool("subagent"),
        asks("OpenCode asks permission to shell /usr/bin/printf fixture"),
        asks("Which colour?"),
        ended(TurnOutcome::Completed),
        ended(TurnOutcome::Failed {
            reason: Some("provider.invalid-request".to_owned()),
        }),
        EventKind::Idle,
    ] {
        assert!(has(kind.clone()), "{kind:?}");
    }
    assert!(!has(EventKind::Unknown));
}

/// An MCP server's form belongs to no conversation (`global`), which the daemon would refuse.
#[test]
fn a_form_of_no_conversation_is_reported_without_one() {
    let event = events::normalize(
        r#"{"type":"form.created","data":{"form":{"id":"frm_1","sessionID":"global","title":"Sign in","fields":[]}}}"#,
    )
    .unwrap();

    assert_eq!(
        events::bridge_arguments(&event).unwrap(),
        [
            "agent", "report", "--state", "waiting", "--dialog", "Sign in"
        ]
    );
}
