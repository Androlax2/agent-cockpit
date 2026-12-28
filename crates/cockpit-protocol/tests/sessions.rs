//! The wire form of the session commands and views (#31).
use cockpit_protocol::{
    Command, LaunchKindView, LaunchView, QuotaStopCauseView, QuotaStopStatusView, QuotaStopView,
    Reply, SessionStateView, SessionView, StopTargetView, TaskBudgetView, decode_request,
};
use serde_json::json;

#[test]
fn a_session_new_round_trips_with_only_the_options_it_was_given() {
    let wire = json!({
        "id": 1,
        "command": {"kind": "session-new", "dir": "/p/app", "clone": "feature/x"}
    });

    let request = decode_request(&wire.to_string()).unwrap();

    assert_eq!(
        request.command,
        Command::SessionNew {
            dir: "/p/app".to_owned(),
            agent: None,
            prompt: None,
            clone: Some("feature/x".to_owned()),
            model: None,
            effort: None,
            compaction_threshold: None,
        }
    );
    assert_eq!(serde_json::to_value(request).unwrap(), wire);
}

#[test]
fn a_session_new_carries_its_compaction_threshold_in_the_providers_words() {
    let wire = json!({
        "id": 1,
        "command": {"kind": "session-new", "dir": "/p/app", "compaction_threshold": "15%"}
    });

    let request = decode_request(&wire.to_string()).unwrap();

    assert_eq!(
        request.command,
        Command::SessionNew {
            dir: "/p/app".to_owned(),
            agent: None,
            prompt: None,
            clone: None,
            model: None,
            effort: None,
            compaction_threshold: Some("15%".to_owned()),
        }
    );
    assert_eq!(serde_json::to_value(request).unwrap(), wire);
}

#[test]
fn a_session_budget_names_its_minutes_or_no_limit() {
    for (budget, wire_budget) in [
        (TaskBudgetView::Minutes(90), json!({"minutes": 90})),
        (TaskBudgetView::NoLimit, json!("no-limit")),
    ] {
        let wire = json!({
            "id": 2,
            "command": {"kind": "session-budget", "session": "s0123456789ab", "budget": wire_budget}
        });

        let request = decode_request(&wire.to_string()).unwrap();

        assert_eq!(
            request.command,
            Command::SessionBudget {
                session: "s0123456789ab".to_owned(),
                budget,
            }
        );
        assert_eq!(serde_json::to_value(request).unwrap(), wire);
    }
}

#[test]
fn a_session_budget_without_its_budget_is_refused() {
    let wire = json!({"id": 3, "command": {"kind": "session-budget", "session": "s0123456789ab"}});

    let rejection = decode_request(&wire.to_string()).unwrap_err();

    assert_eq!(
        rejection.error.code,
        cockpit_protocol::ErrorCode::InvalidRequest
    );
}

#[test]
fn a_session_list_without_ended_lists_the_open_sessions() {
    let wire = json!({"id": 2, "command": {"kind": "session-list"}});

    let request = decode_request(&wire.to_string()).unwrap();

    assert_eq!(request.command, Command::SessionList { ended: false });
}

#[test]
fn a_session_view_names_its_state_and_latest_launch_on_the_wire() {
    let view = SessionView {
        id: "s0123456789ab".to_owned(),
        agent: "claude".to_owned(),
        checkout: 4,
        holds_checkout: true,
        working_dir: "/p/.parallel/app/feature-x".to_owned(),
        conversation: Some("c-1".to_owned()),
        model: None,
        effort: None,
        budget_minutes: None,
        budget_spent: false,
        design_link: None,
        state: SessionStateView::Stopping {
            to: StopTargetView::Restart,
        },
        reason: None,
        revision: 3,
        created_at: 100,
        changed_at: 200,
        launch: Some(LaunchView {
            number: 9,
            kind: LaunchKindView::Restore,
            launched_at: 150,
            account: None,
            switched_from: None,
            passed_over: Vec::new(),
            harness_trust: None,
        }),
        exit: None,
        changed_start_files: Vec::new(),
        restart_pending: false,
        finished: false,
        coordinator_grants: Vec::new(),
        inbound_message: None,
        compaction_threshold: None,
        sign_in_needed: None,
        kept_sandbox: None,
        quota_stop: None,
    };

    let wire = serde_json::to_value(Reply::Session {
        session: Box::new(view),
    })
    .unwrap();

    assert_eq!(
        wire,
        json!({
            "kind": "session",
            "session": {
                "id": "s0123456789ab",
                "agent": "claude",
                "checkout": 4,
                "holds_checkout": true,
                "working_dir": "/p/.parallel/app/feature-x",
                "conversation": "c-1",
                "design_link": null,
                "state": {"kind": "stopping", "to": "restart"},
                "reason": null,
                "revision": 3,
                "created_at": 100,
                "changed_at": 200,
                "launch": {"number": 9, "kind": "restore", "launched_at": 150}
            }
        })
    );
}

#[test]
fn a_session_state_or_launch_kind_from_a_newer_daemon_reads_as_unknown() {
    let state: SessionStateView = serde_json::from_value(json!({"kind": "hibernating"})).unwrap();
    let kind: LaunchKindView = serde_json::from_value(json!("migrate")).unwrap();

    assert_eq!(
        (state, kind),
        (SessionStateView::Unknown, LaunchKindView::Unknown)
    );
}

#[test]
fn a_turn_the_network_ended_is_a_stop_whose_cause_is_network() {
    let stop = QuotaStopView {
        cause: QuotaStopCauseView::Network,
        stopped_at: 100,
        account: None,
        resets_at: None,
        switched_at: None,
        inferred_from: None,
        status: QuotaStopStatusView::Waiting,
    };

    assert_eq!(
        serde_json::to_value(&stop).unwrap()["cause"],
        json!("network")
    );
}

#[test]
fn a_stop_from_a_daemon_that_sends_no_cause_is_a_quota_stop() {
    let stop: QuotaStopView = serde_json::from_value(json!({
        "stopped_at": 100,
        "account": null,
        "resets_at": null,
        "switched_at": null,
        "status": {"kind": "waiting"}
    }))
    .unwrap();

    assert_eq!(stop.cause, QuotaStopCauseView::Quota);
}
