# Provider conformance

Part of [#51](https://github.com/Androlax2/agent-cockpit/issues/51): one fixture
suite for Claude Code, Codex and OpenCode, with explicit unsupported items and
remaining acceptance gaps. Passing this suite proves adapter behavior against
controlled inputs, not signed-in model access or full native conformance.

## Run the suite

From the repository root, with the locked dependencies already cached:

```sh
make provider-conformance
```

The [Make target](../Makefile) runs the provider API and three adapter packages,
then the daemon package's `provider_conformance` test binary, serially through
the existing build runner. Each invocation uses two build jobs and two test
threads, locked/offline dependencies, and nextest's default exclusion of ignored
tests. Missing prerequisites fail visibly; the target installs nothing.

Only the test processes' `OPENCODE_CONFIG_CONTENT` is removed: OpenCode launch
tests must not merge the caller's real inline configuration. No installed harness
or account is required. Executed sign-in tests use fake programs; native sign-in
and model probes remain ignored. The daemon target instantiates adapters directly;
it does not use shared Git/project fixtures or launch a daemon.

## Nightly check of the latest harnesses

[harness-conformance.yml](../.github/workflows/harness-conformance.yml) runs every night
(03:17 UTC) and on manual dispatch. [tools/harness_conformance.py](../tools/harness_conformance.py)
installs the latest release of each harness from npm (`@anthropic-ai/claude-code`,
`@openai/codex`, `opencode-ai`), checks that `--version` prints the installed version, and runs
that adapter's ignored `tests/conformance.rs` against it with `cargo nextest run --locked -p
cockpit-<adapter> --test conformance --run-ignored only`. The live tests read the harness's
`--help`, its environment names and hook events, and run the runtime probe; none needs a
provider account.

| Outcome | What the workflow does | Token |
| --- | --- | --- |
| A version passes and is not on the adapter's `tested-versions.txt` | Opens one pull request adding that line, from branch `harness-conformance/<adapter>-<version>`. Nothing merges it; its checks run like any pull request's. At most one such pull request per adapter is open, and an existing branch is never overwritten: delete the branch of a pull request closed without merging to let the next night open it again | The release proposal App (contents read, pull requests write) and deploy key, through the `release-proposal` environment, as the release proposal drafts |
| A version fails | Opens an issue per adapter naming the version and the stage that failed (`install`, `version`, `conformance`, or `cargo` when the build or toolchain failed before the live checks could say anything about the harness), updates it when the failure changes, and closes it when the adapter passes again | The workflow's `GITHUB_TOKEN`, `issues: write` in the `report` job only |
| A version passes and is listed | Nothing | None |

The job that installs from npm has a read-only token and no secret. A manual dispatch defaults
to a dry run: it tests the harnesses, then prints what it would open or close, without minting the
App token or reading the deploy key. Run the tool's own tests with `make harness-conformance-check`;
they use a fake npm, a fake cargo, a fake GitHub and a bare Git remote.

## Six-area contract

Tested versions (each adapter's `tested-versions.txt`, #732): **Claude Code 2.1.316**,
**Codex 0.166.0**, **OpenCode 1.19.5, 1.19.6 and 2.2.5**. These are the versions the adapters report
`Tested` on, not a claim that every row was measured natively on each of them.

Qwen Code (#1446) lists **0.28.4**: its adapter is built from that version's source and fake
programs, and the owner's ignored live test passed on it
([command](../crates/cockpit-qwen/README.md#tests)); on any other version its capabilities are
`probed` or `discovered`. The nightly check does not install it yet, and the table below does not cover it.

| Area | Claude Code | Codex | OpenCode |
| --- | --- | --- | --- |
| Delivery receipts | Direct delivery returns `Unsupported`; terminal input is a fallback instruction, not an execution receipt | Idle submit returns `StartedTurn`; busy submit returns `JoinedTurn`; steer/end race and server refusals covered | Authenticated inbox submit returns `Accepted`, not proof a turn started or completed |
| Resume | Requested conversation retained with `--resume` | Requested thread retained by launcher and TUI resume arguments | Requested session retained with `--session`; invalid native session IDs refused |
| Cancellation | Direct delivery unsupported; terminal Escape has no affirmative interruption receipt | Active turn returns `Interrupted` after server acknowledgement; no active turn is refused | `Interrupted` only after authenticated affirmative abort; false/refused responses fail |
| Command discovery/invocation | Unsupported: exact `Commands` capability refusal before socket access | Unsupported: exact `Commands` capability refusal before socket access | Authenticated launch endpoint; command name, description and source retained (OpenCode 2 names no source or message); an invocation's answer is not completion evidence |
| Evidence retrieval | Unavailable; no provider trait operation exists | Unavailable; no provider trait operation exists | Unavailable; no provider trait operation exists |
| Capability provenance | A version in `tested-versions.txt` reports `Tested`; another version is `Probed` when the runtime probe finds every flag, name and event, and loses the capabilities whose requirement is missing; any other or unknown version reports `Discovered` | A version in `tested-versions.txt` reports `Tested`; 0.166.0 got there after separate native capability validation (#436), and a version is added only after the same checks. 0.161.0 and different/unknown versions are unverified | Same policy; unknown version is unverified for every reported capability |

### Executable anchors

- **Receipts/cancellation:** [Codex delivery tests](../crates/cockpit-codex/tests/delivery.rs)
  (`a_message_to_an_idle_conversation_starts_a_turn_on_its_thread`,
  `a_message_while_a_turn_is_under_way_joins_that_turn`,
  `a_cancel_without_a_turn_under_way_is_refused`) and
  [OpenCode server tests](../crates/cockpit-opencode/tests/server.rs)
  (`the_provider_delivers_literal_inbox_text_and_cancels_through_the_launch_server`,
  `the_provider_preserves_server_refusals_and_does_not_claim_a_refused_cancel`).
  [Claude input tests](../crates/cockpit-claude/tests/input.rs) cover terminal
  fallback and refuse submission into dialogs or unknown activity.
- **Resume:** each adapter's launch tests retain the requested identity:
  [Claude](../crates/cockpit-claude/tests/launch.rs),
  [Codex](../crates/cockpit-codex/tests/launch.rs),
  [OpenCode](../crates/cockpit-opencode/tests/launch.rs).
- **Commands:** OpenCode's
  `the_provider_lists_commands_with_their_source_and_invokes_one` exercises the
  real `Provider` methods with an authenticated loopback fixture. The new
  [shared contract tests](../crates/cockpit-daemon/tests/provider_conformance.rs)
  exercise actual Claude/Codex refusal methods, Claude's direct-delivery fallback,
  and all three adapters' unknown-version provenance without opening sockets.
- **Evidence/provenance:** each adapter's capabilities tests explicitly check
  unavailable evidence and pinned/changed versions:
  [Claude](../crates/cockpit-claude/tests/capabilities.rs),
  [Codex](../crates/cockpit-codex/tests/capabilities.rs),
  [OpenCode](../crates/cockpit-opencode/tests/capabilities.rs).
  The [provider contract](../crates/cockpit-provider-api/src/lib.rs) has no evidence
  retrieval method; this suite does not invent a successful substitute.

## Native evidence and remaining acceptance

`Tested` is the adapter's existing metadata policy for its pin. Supplying a pin
to a constructor or replaying a recorded event is not a new native measurement.
Keep these boundaries separate from fixture pass/fail:

| Evidence | What it establishes | What remains open |
| --- | --- | --- |
| [#419 instruction captures](../crates/cockpit-daemon/tests/instruction_fixture/README.md) | Real daemon launches deliver brief/MCP input to a local canned model: Claude 2.1.316 print mode, Codex 0.166.0 TUI/app-server, OpenCode 1.19.5 TUI; Claude/OpenCode advertise the native skill | Signed-in recognition and Claude TUI parity unmeasured. Claude TUI failed `SELF_SIGNED_CERT_IN_CHAIN` before model input. Stored receipts predate the model-drain fix and retain their original hashes |
| [Codex capability revalidation](../crates/cockpit-codex/tests/fixtures/codex-0.166.0/README.md), #436 | Account-free native Linux 0.166.0 Resume, Events, Submit, Cancel and Outcome; historical schemas reused without relabelling captures | WSL2 native acceptance and signed-in model behavior are not established by Linux canned responses |
| [Codex approval routing acceptance](acceptance/436-codex-approval-routing.md), #436 | Signed-in Linux 0.166.0 delivered start reaches the persistent TUI after delivery disconnects; TUI returns `cancel` and matching turn is interrupted. Receipt `edeea0394e55`: 1 passed, 19 skipped, exit 0. Account-free start/steer also passed | Signed-in steer, other platforms and daemon-launched recognition are not established. Earlier keymap/rule refusals remain failed receipts; future account use requires fresh approval |
| [OpenCode native events](../crates/cockpit-opencode/tests/fixtures/opencode-1.19.5/README.md), #417 | Recorded 1.19.5/Bun 1.4.4 tool, permission-rejection and aborted-turn events plus bridge reports; no account used | Persisted completion is a **known failure**, #516: completed → trailing busy → idle clears the stored outcome. Event replay is not proof of persisted completion |
| [OpenCode 2 session](../crates/cockpit-opencode/tests/fixtures/opencode-2.2.5/README.md), #1492 | A whole 2.2.5 session from its launch words, with the terminal UI in a terminal and a local model: every kind of turn, its reports, resume, a killed session; no account used | Signed-in model behavior, a saved credential's sign-in answer and a session inside the native sandbox are not established |

Other fixture payloads retain their recorded native or schema-derived provenance.
Skipped native tests are not passes. The suite does not establish actual sandbox
enforcement, model understanding, a native review gate result, or owner authority.
Total-context measurement remains #479.

Shared daemon Git/project fixture isolation remains #526. The conformance target
does not invoke those project-building tests. Its ordinary Rust checks also run
under the existing workspace test gate; that broader gate has its own fixture
boundaries and is not replaced by this focused command.
