# cockpit-cli

Owns the `cockpit` command line: it parses verbs and renders their results.

The installed command is `torlek`. The internal package description above is retained until #570.

**Depends on:** `cockpit-client` and `cockpit-protocol` for daemon verbs, and
the capability crates whose verbs must work without the daemon, listed in
[report 02](../../docs/design/greenfield/02-crate-architecture.md) (#77). The
`cli -> client/protocol/offline capabilities only` rule of
`cockpit-workspace-rules/tests/crate_graph.rs` fails when the CLI reaches any other product crate.
**Used by:** nothing; it is a frontend.

## Verbs

| Verb | Works without the daemon | Owner |
| --- | --- | --- |
| `torlek config show [--project DIR] [--set KEY=VALUE]...` | yes | `cockpit-config` |
| `torlek config reload` (a running daemon applies the owner's changed session settings, #354) | no | `cockpit-sessions` |
| `torlek project add DIR [--name NAME]`, `torlek project list` | no | `cockpit-projects` |
| `torlek project remove PROJECT` (name or id): unregisters an idle project; deletes nothing on disk, keeps its ended sessions and finished items, prints its clones' paths | no | `cockpit-projects` |
| `torlek checkout list [PROJECT]` | no | `cockpit-projects` |
| `torlek checkout clone PROJECT BRANCH`, `torlek checkout review PROJECT PULL_REQUEST` | no | `cockpit-projects` |
| `torlek session review PROJECT PULL_REQUEST [--agent NAME] [--model MODEL] [--effort LEVEL] [--compaction-threshold VALUE]` (#60): `checkout review`, then `session new` in that clone with a first message asking for a review (read the diff, run the tests, report by severity; no push, no comment on the pull request); two requests, so a session that does not start leaves the clone, which the sweep removes | no | `cockpit-projects`, `cockpit-sessions` |
| `torlek checkout claim CHECKOUT HOLDER`, `torlek checkout release CHECKOUT HOLDER` | no | `cockpit-projects` |
| `torlek checkout sweep [--dry-run]`, `torlek checkout push CHECKOUT` | no | `cockpit-projects` |
| `torlek storage`: registered clone `target/` apparent bytes, each clone's prune verdict and the eligible total, then what the latest session ends removed or kept and why, and per area (build folders, session temp folders, check outputs, database, backups, logs) apparent bytes, what its prune would retire and a total; read-only, owner-only; exits 1 for incomplete, unavailable or truncated results | no | `cockpit-projects` |
| `torlek storage outputs [prune]`: per project, check output the owner's age and budget policy selects (dry run), and with `prune` retires its files; receipts, tails and each check's newest run stay; owner-only; exits 1 for kept, unmeasured or left-out outputs | no | `cockpit-processes`, `cockpit-verification` |
| `torlek storage database [prune]`: database size, what retention selects among ended sessions' launch context and finished command runs' output (dry run), and with `prune` retires it; change-feed history and backups kept; identity and audit rows stay; owner-only; exits 1 when the pass stopped early | no | `cockpit-sessions`, `cockpit-approvals`, `cockpit-turso` |
| `torlek storage prune`: preview/prepare, explicitly confirm an immutable plan, inspect its status, or abandon inactive cleanup while retaining all files; Linux mount proof and owner policy required; no whole-clone cleanup | no | `cockpit-projects` |
| `torlek usage quota`: each provider account's plan windows as the daemon last read them (used share, state, reset, the queue's pace through it), whether the reading is current, and the last failed refresh; owner-only (#58) | no | `cockpit-usage`, read by the daemon |
| `torlek usage cost [--days N]`: what each account's replies cost at the provider's API prices, one line per UTC day, provider, account and project over the last N days (7 by default, at most 366), then the exact total; replies of a model with no known price are counted and named, never priced by guess; owner-only (#699) | no | `cockpit-usage`, read by the daemon |
| `torlek usage digest [--days N]`: each UTC day's time with the agent (overlapping sessions counted once), sessions, turns, approvals granted and cost, one indented line per project, and the provider incidents of the day, over the last N days (7 by default, at most 366); a day with nothing says so; owner-only (#700) | no | `cockpit-usage`, read by the daemon |
| `torlek ask run [--cwd DIR] [--write DIR]... [--host HOST]... [--no-wait] --reason TEXT COMMAND`, `--wait ID`, `--check` (agent socket) | no | `cockpit-approvals` |
| `torlek ask guide [--cwd DIR]` (steps on standard input), `--wait ID` (agent socket) | no | `cockpit-approvals` |
| `torlek ask service NAME --reason TEXT` (agent socket): asks ahead for a service the project declares, #880; `containers --port PORT` asks for a port the project's verified engine publishes, #390 | no | `cockpit-sandbox`, `cockpit-containers` |
| `torlek approval list [--all [--since TIME]]`, `show ID`, `approve ID --revision R --digest D [--always]`, `always [revoke ID]` (#1387), `decline ID`, `edit ID --revision R COMMAND`, `input ID` (the line typed comes from standard input) | no | `cockpit-approvals` |
| `torlek guide show ID`, `answer ID STEP [ANSWER]`, `stuck ID STEP NOTE`, `close ID` | no | `cockpit-approvals` |
| `torlek init`, and `torlek` alone until the setup is done: the first-run checklist (host readiness, sandbox and approvals, provider, sign-in, project, first session), each step `done`, `todo`, `waits` or `unknown` with its next action, and the one action to take now on the last line; writes nothing; `torlek` alone prints the usage once every step is done or `unknown` (#100) | partly: without a daemon it reads the configuration and names the daemon as the first action | `cockpit-cli`, from the daemon's readiness report, projects and sessions |
| `torlek doctor [--project DIR]`: the active profile, its directories, daemon, tmux server and unit, and every other installation seen (#196, #134); then one line per requirement with its status (report 09) and a `next:` line when it is not available; exits 1 only when one is `missing-prerequisite` or `unsupported` (#50) | partly: without a daemon it reads the configuration and names the daemon as missing | `cockpit-cli` for the installations, `cockpit-readiness`, served by the daemon, for the requirements |
| `torlek version [--all]`: version and source revision; `--all` adds the profile, the build, the release bundle's manifest and, from the running daemon, its release, the database schema and each live session's bundle (#96, #196, #64) | yes: no daemon is reported, not an error | `cockpit-cli` |
| `torlek update [status \| check \| later \| skip \| checks on\|off]`: a newer release of this installation's channel, the commands to install it by hand, and the owner's choices: postpone three days, skip a version, automatic checks on or off (#617); `status` answers the TUI's JSON and checks when the day's check is due (#1497) | yes: reads the manifest and a cache; `check` asks the release list, nothing else | `cockpit-cli` |
| `torlek upgrade VERSION`: installs the release on offer with that release's checked `install.sh`, from a transient user unit; backs up the database, switches the link, reinstalls the daemon and goes back to the old release when the new daemon does not answer; `upgrade.json` holds each step and `update status` reports it; without VERSION it says what it would do; refuses in a session; `TORLEK_UPGRADE_WAIT_SECONDS` (default 120) is how long the new daemon may take to answer (#1497, [decision](../../docs/decisions/2026-12-22-1497-upgrade-verb.md)) | partly: needs the profile's installed daemon unit, which it stops and starts | `cockpit-cli`, `install.sh`, `torlek-daemon backup` and `restore` |
| `torlek daemon install`: the active profile's daemon as a systemd user unit or launchd agent, started now, and on systemd the profile's `torlek-notify.service` bound to `graphical-session.target` unless `[notify] autostart = false`; refuses the default profile beside a legacy Cockpit (#134, #1126) | yes | `cockpit-cli` |
| `torlek session new DIR [--agent NAME] [--prompt TEXT] [--clone BRANCH] [--model MODEL] [--effort LEVEL]` (#701), `list [--ended]`, `restart ID\|--all`, `sleep\|wake\|resume\|end ID`, `send ID MESSAGE`, `cancel ID`, `end --finished` (every session the task list says finished, #157), `link ID URL` | no | `cockpit-sessions` |
| `torlek session grant ID observe-sessions\|message-sessions\|start-sessions\|end-sessions [--per-hour N] [--max-active N] [--without-confirmation]`, `revoke ID PERMISSION`, `grants ID` (the grants, with a start grant's terms, and the audit, newest first), #410, #739, #713 | no | `cockpit-authorization`, through the daemon |
| `torlek agent sessions [--watch]`, `message ID TEXT`, `start DIR [--prompt TEXT] [--clone BRANCH] [--model MODEL] [--effort LEVEL]`, `end ID` (agent socket, each under its coordinator grant; a confirmed start waits like `ask run`; an end reaches only a session the sender started whose item is done, #713), #410 | no | the daemon's coordinator kit |
| `torlek session show ID` (in the manager's viewer, waking it when asleep; prints the session, and for an agent that exited by itself its exit status and last lines, #629; an ended or failed session is only described, with the command that resumes it, #630) | no | the daemon's manager session |
| `torlek provider list` (the names `--agent` takes, whether each resumes and reports `events`) | no | the daemon's wiring |
| `torlek tui` (opens the manager session with the `torlek-tui` installed beside `torlek`, then attaches to it) | no | the daemon's manager session |
| `torlek notify` (runs the `torlek-notify` installed beside `torlek` with the daemon's socket, the state directory and the owner's `[notify]` settings, #62); `torlek notify away on\|off` (writes or removes the away file beside the socket) | no | `cockpit-notify` |
| `torlek todo add TITLE [--project P] [--notes TEXT] [--kind KIND] [--priority 1-6] [--after ID]...`, `list [--project P] [--all]`, `show ID`, `start ID`, `done ID [--summary TEXT]`, `delete ID`, `edit ID [--revision R] [--title T] [--notes TEXT]` (agent socket in a launched session, else the owner's; a session edits only the title and notes of what it filed and nobody started, audited, #714) | no | `cockpit-tasks` |
| `torlek todo propose TITLE --why TEXT [--project P]`, `blocked TITLE --why TEXT` (agent socket) | no | `cockpit-tasks` |
| `torlek workflow presets`, `list [--project P] [--all]`, `show ID`, `packet ID`, `complete ID --changed T --checked T --outcome T [--needs-human T] [--evidence REF]... [--waive REQUIREMENT]...`, `release ID [handoff flags]`, `block ID ACTION --detail TEXT`, `unblock ID` (agent socket in a launched session, else the owner's) | no | `cockpit-workflows` |
| `torlek workflow begin ID`, `checkpoint ID NOTE` (agent socket); `start ITEM [--preset NAME]`, `cancel ID` (the owner's) | no | `cockpit-workflows` |
| `torlek check run CHECK --project P [--checkout PATH]` (the owner's: prints the run's output and receipt, exits 0 only on a pass), `gate [--project P] [--checkout PATH]` (one line per check: status, receipt, next action; exits 0 only when the gate passed), `claim CHECK STATEMENT` (agent socket; recorded unverified) | no | `cockpit-verification` |
| `torlek queue explain [ITEM]` (why each open item waits), `dispatch` (a scheduling pass now) | no | `cockpit-scheduling` |
| `torlek --skill` (the whole agent manual in one read), `torlek docs [TOPIC]` (the topics, or one), `torlek brief [--measure]` (a launched session's launch brief; `--measure` adds the context budget in bytes and the harness's own context in tokens at the latest turn's end, agent socket) | no | `cockpit-agent-context`, served by the daemon |
| `torlek mcp` (an MCP server on standard input and output: the topics as resources, the `torlek_docs` and `torlek_brief` tools) | no | `cockpit-agent-context`, served by the daemon |
| `torlek todo edit ID --kind KIND`, `priority ID LEVEL`, `queue`/`unqueue`/`approve`/`decline`/`reopen ID`, `after`/`unwait ID ON...`, `image add ID FILE`, `image get ID NUMBER FILE`, `draft save (ID \| --new PROJECT)`, `drafts`, `draft discard` | no | `cockpit-tasks` |

`torlek todo` (and `docs`, `brief`, `mcp`, `--skill`) picks its socket from `TORLEK_LAUNCH_TOKEN`: a launched session's verbs go to
the agent socket, where the daemon identifies it; without the token they are the owner's.
`show` ends with `next:`, what has to happen for the item to move.

Every verb serves one profile (#196): `--profile NAME` before the verb, else the command's name
(`torlek-next` is profile `next`), else `$TORLEK_PROFILE`, else the build's own: `torlek` for a
release bundle, `dev` for any other build. A development build reaches `torlek` only through
`--profile torlek`; an inherited `TORLEK_PROFILE=torlek` is ignored, and `config show` and
`doctor` say so. The profile names every directory (`torlek-<name>`), the socket and the tmux
server.

Usage errors exit 2; configuration errors exit 1 with the file and line at fault. A daemon
verb's refusal prints `torlek: refused [<code>]: <message>` and says when nothing changed. It exits
75 (sysexits' `EX_TEMPFAIL`) for `busy`, the one code worth retrying later, and 1 for every other
code, a code this version does not know included (#1336).

`torlek ask run` and `torlek ask guide` keep `ask-to-run`'s exit codes: the command's own
once it ran, 125 declined or the guide closed, 124 still pending after
`TORLEK_ASK_WAIT_SECONDS` (default 540; `--wait ID` waits on), 126 the daemon unreachable
(with the fix), 3 stuck on a guide step, 75 the daemon was busy (the request was not filed; a
ran command's own 75 looks the same), 1 any other refusal. `--no-wait` files the request
and exits 124 at once, so the agent goes on working and collects the answer with `--wait ID`.
An identical ask (same session, command and directory) while one is pending files nothing: it
prints `already asked`, with the pending id and a note that the new reason was dropped (#1335).
An approved run is confined (#1387): it writes only its project's checkout, a `/tmp` of its
own and each `--write DIR`, and reaches only each `--host HOST` (`host` or `host:port`). The
folders and hosts are on the owner's card and in the digest. Each limit the run hit is printed
as `torlek: the run hit a limit: ...`, and `approval show` lists the card's `limits:` and the
result's `hit a limit:` lines.
`torlek ask service` does not wait: it exits 124 while the owner is asked, 0 once the service is
allowed, 125 denied.
`approval show` lists the kinds of hidden characters escaped, the changed build files the
command runs and the `timeout` hint; `approval list` folds a long command behind an explicit
"more". The owner's verbs print commands,
directories and reasons under the daemon's display rules, and count guide steps from 1.
