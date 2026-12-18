# OpenCode 2.2.5

Recorded on Linux x86-64 on 2026-12-18 from the owner's installed OpenCode 2.2.5 (#1492), in an
isolated home with a local canned model: no account, no credential and no paid model call.

- `help.txt`, `serve-help.txt`: what `opencode --help` and `opencode serve --help` printed, less
  trailing spaces. `tests/probe.rs` runs the probe on them.
- `form.replied.json`, `form.cancelled.json`: written from the event schemas at tag `v2.2.5`
  (`packages/schema/src/form.ts`), not recorded: the run answers no form between turns.
- [`captured/events.jsonl`](captured/events.jsonl): the 29 events the plugin forwarded, in
  order. Two fields are the plugin's, not OpenCode's: `data.name` on a tool's end and
  `data.tokens` on a turn's end, both from OpenCode events just before.
- [`captured/reports.jsonl`](captured/reports.jsonl): the `torlek agent report` words the built
  bridge ran for each. `tests/bridge.rs` replays every event and compares.
- [`captured/receipt.json`](captured/receipt.json): the program's digest, the digests of the
  raw records, and what was redacted.

## What the run proves

`tests/session_conformance.rs` runs the words of `Provider::launch` in a terminal and types as
Torlek does. It fails unless all of this holds:

- A first message starting with `-` is submitted, and typed messages start turns.
- The brief is in every agent and compaction request; a skill shown to the model is listed and
  a hidden one never is; Torlek's MCP tool is called by its own name.
- The server answers 401 without the launch's password, and a tool sees no password variable.
- A completed, a refused, a questioned, a failed and an interrupted turn, a subagent whose
  events stay out, and a compaction each become the right report. Escape twice interrupts.
- `exit` ends the session with status 0 and stops the server. Resuming shows the conversation;
  killing the launcher stops the server; an unknown conversation is refused.
- Nothing starts OpenCode's shared background service.

`tests/sign_in_conformance.rs` passes on 2.2.5 too: signed out in an empty home, signed in with a
placeholder key in the environment.

Not covered: a signed-in model, a saved credential's `auth list` answer (its shape is from the
source at tag `v2.2.5`), the conversion of OpenCode 1's conversations (fake answers in
`tests/session.rs`), and a session inside Torlek's native sandbox.

## Reproduce

```sh
COCKPIT_OPENCODE_PROGRAM=~/.opencode/bin/opencode CARGO_BUILD_JOBS=2 \
  cargo nextest run --locked -p cockpit-opencode --test session_conformance --run-ignored only
```

Set `COCKPIT_OPENCODE_CAPTURE_DIR` to a new directory to record the events and reports.
