# Each project has its own sandbox mode, and a session keeps the mode of its first launch

Status: accepted

Issue #1520.

Decided by Theo, 2026-12-28:

- **The mode is the owner's alone.** `agents.sandbox` is the default and
  `[agents.project_sandbox]` sets one project's, by the name `torlek project list` shows. A
  project's own file cannot set either: an agent can write that file.
- **A session keeps its recorded first launch's mode, in both directions**, at every wake,
  resume, restart and restore. Its conversation is in the home that launch had (#969), so this
  replaces #969's refusal, which made one setting change strand every open session. The mode is
  read from `sandbox_launches`, which the daemon writes in the launch's transaction, never from
  anything an agent writes. A session kept in a mode its project no longer has says so at each
  launch and in `torlek session show`.
- **A sandboxed session starts none where agents run unsandboxed.** The prompt it writes would
  run with the owner's rights. It is refused before the owner is asked, and again when an
  approved start is carried out; a session not known to run unsandboxed counts as sandboxed.

Follows from those, chosen in the implementation:

- **No record, no launch.** A session that was launched but has no recorded mode is refused.
  #969 read it as unsandboxed, which would have been a guess with the owner's rights. The cost
  comes at the upgrade: an open session last launched before #61 recorded modes goes to `failed`
  at the first restore, under `"off"` too, and its work moves to a new session.
- **Rejected:** moving a session to its project's new mode at its next launch, since it would
  need the conversation copied across the sandbox's edge, which #969 rules out.

Open, for the owner to decide:

- **Messages cross.** A sandboxed session holding `message-sessions` may message an unsandboxed
  one, which wakes it if it sleeps.
- **A shared checkout crosses.** A sandboxed session can write its checkout's `.claude/` and
  `.mcp.json`, which an unsandboxed session there reads as its settings at its next launch: a
  wake by the message above, a restart or a restore. Together the two can run what a sandboxed
  session wrote with the owner's rights, without a step by the owner.

Evidence: `crates/cockpit-daemon/tests/sandbox_per_project.rs`.
