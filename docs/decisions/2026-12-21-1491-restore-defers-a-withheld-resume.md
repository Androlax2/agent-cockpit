# A restore whose provider withholds `resume` leaves the session asleep, and a lost launch variable takes away only what it is set for

Status: accepted

Issue #1491. Decided by the worker. On 2026-12-15 Claude Code 2.1.347 lacked
`CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS`, its probe took every capability away, and the daemon's
restore moved four Claude sessions with named conversations to `failed`.

- **Restore defers when the provider withholds `resume`.** A session with a named conversation
  whose provider withholds `resume` (`Capabilities::withheld`, the probe's refusal) goes
  `asleep` with `restore deferred: <provider> cannot resume a conversation now: <reason>`, not
  `failed` (`Lifecycle::restore_deferral` in `crates/cockpit-sessions/src/lifecycle.rs`). The
  probe runs once per daemon start, so the refusal describes the provider at that start, not
  the session; a wake after a start that finds `resume` again reopens the conversation. A real
  launch failure, a missing conversation, or a provider that never offers `resume` still fails
  the reopen. So does a session with no recorded sandbox mode; a changed sandbox setting no
  longer does (#1520).
- **A missing launch environment name takes away what it is set for.** Claude Code ignores a
  variable it does not read, so a lost name never stops a launch or a resume
  (`environment_blocks` in `crates/cockpit-claude/src/probe.rs`). The SessionEnd hook timeout
  gives only the bridge's last report time, so it takes away `events`, `outcome` and `inbox`,
  as a lost hook event does. `CLAUDE_CODE_DISABLE_AGENT_VIEW` still takes everything away:
  without it a conversation may move to a process whose hooks report for another session
  (`2026-10-31-184-claude-launch-without-background-daemon.md`). `torlek doctor` shows the
  probe summary, which still names the lost name and what it takes away.
- **Both, not one.** Narrowing alone leaves the next lost `--resume` flag to fail every
  session again; deferring alone keeps stripping `resume` for a variable that never gated it.
- **Rejected:** deferring for any provider without `resume`, because one that never offers it
  would keep its sessions asleep with nothing that could ever wake them; failing stays the
  honest answer there.
- **Rejected:** probing again when a session is opened, because the version is discovered once
  per start and a probe reads the whole program, which takes seconds.

Evidence: `cockpit-daemon` `tests/sessions.rs`
`a_restore_while_the_provider_withholds_resume_leaves_the_session_asleep_with_its_conversation`,
`a_deferred_restore_wakes_on_open_with_its_conversation_once_the_provider_resumes`,
`a_failed_restore_is_reported_and_not_retried`; `cockpit-claude` `tests/probe.rs`
`a_lost_sessionend_hook_timeout_takes_away_only_what_the_bridge_reports`.
