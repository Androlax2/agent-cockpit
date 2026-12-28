# Torlek user guide

The [README](../README.md) installs Torlek and the [quickstart](QUICKSTART.md) walks through a first session.
This guide is the detailed reference behind them.

Torlek runs your coding agents in terminal sessions and keeps their work, questions and approvals together.
One installation belongs to one person, with a CLI and terminal UI backed by a per-user daemon and tmux.
Agents run in Torlek's native sandbox by default ([#833](https://github.com/Androlax2/agent-cockpit/issues/833)); a host without it refuses every launch rather than run an agent unsandboxed. You still decide which requests an agent asks you to run.

This is **Alpha 1 for Linux and WSL2**, built under `crates/` beside the running legacy product.
Alpha state may reset between releases; keep your work in Git and do not rely on alpha state migrating to beta.
Existing desktop users can find their commands and demo screenshots in the [legacy operator guide](legacy/README.md).

## Install status

Install a release archive as the [README](../README.md#install-from-the-command-line) shows.
Alpha 1 uses archive installation; other packaging (#563/#565) is deferred to Alpha 2. The Arch AUR recipe (#562) is prepared in Alpha 1 beside the archive, not as its prerequisite ([decision](decisions/2026-11-06-562-committed-aur-recipe.md), [recipe](packaging/aur.md)). macOS delivery and Homebrew are deferred beyond Alpha 1 under [#568](https://github.com/Androlax2/agent-cockpit/issues/568), with no restoration milestone assigned.
The root `make install` installs the legacy desktop setup; it is not the Alpha installer.

Developers can build the current greenfield binaries with the pinned Rust toolchain:

```sh
git clone https://github.com/Androlax2/agent-cockpit.git
cd agent-cockpit
cargo build --workspace --locked -j 2
export PATH="$PWD/target/debug:$PATH"
torlek doctor
```

See [Development](DEVELOPMENT.md) for build prerequisites and checks.
`doctor` names missing prerequisites and their next action; building alone does not sign in to a provider.
The steps below start once those prerequisites are ready.

## Platforms and prerequisites

| Platform | Target | Current evidence and limits |
| --- | --- | --- |
| Linux | Native | Linux CI runs the greenfield gate; public archive onboarding is an Alpha release checkpoint |
| macOS | Deferred beyond Alpha 1 | No Alpha 1 download, Homebrew package or macOS acceptance is promised. [#568](https://github.com/Androlax2/agent-cockpit/issues/568) tracks restoration, including unresolved [public CA isolation (#527)](https://github.com/Androlax2/agent-cockpit/issues/527); existing tests do not establish supported installation |
| Windows | Inside WSL2, from Windows Terminal | Linux backend inside WSL2; platform checks run in CI for selected crates; no native Windows daemon |

You need Git, tmux **3.6 or newer**, curl, bubblewrap (`bwrap`, package `bubblewrap`) for the agent sandbox, and a supported provider CLI.
Ubuntu 24.04 (including WSL2) ships tmux 3.4: upgrade tmux before using Torlek.
An existing private tmux server also needs the supported version; upgrading its binary alone does not replace it.
See [tmux prerequisites](DEVELOPMENT.md#tmux-prerequisite) for checks and upgrade guidance.
Linux/WSL2 service installation requires a systemd user manager.
Run `torlek doctor --project /absolute/path/to/project` to check the actual host and project requirements.
The platform checks are described in [Development](DEVELOPMENT.md#verification-policy); they do not establish a signed-in provider conversation on every platform.

## First project and session

The [quickstart](QUICKSTART.md) walks through your first project and session. This section holds the settings behind it.
Run `torlek daemon install` and `torlek init` first, as the [README](../README.md#install-from-the-command-line) shows, make the settings below, then follow the quickstart.

A source build uses the profile `dev` and release bundles use `torlek`; `torlek config show` and `torlek doctor` show which profile and paths you are using.
Use the same profile for every command. To keep a preview's state apart from an existing installation, put `--profile next` before every command, including `daemon install`.

1. Check the sandbox. Agents run in Torlek's native sandbox by default, `sandbox = "required"` under `[agents]`. `torlek doctor` prints a `sandbox` line: `sandboxed:` with the bubblewrap and Landlock versions it found, or what this host lacks and how to fix it (see Sandbox mode under [Configuration and state](#configuration-and-state)); until it is fixed, every agent launch is refused.
   Agents stay off your screen and desktop session by default, `desktop_session = "withheld"` under `[agents]`.
   An unsandboxed agent can be given your display and filtered session bus with this in the owner configuration file (`torlek config show` prints its path), keeping any existing settings:

   ```toml
   [agents]
   sandbox = "off"
   desktop_session = "shared"
   ```

   The sandbox refuses every launch under `shared` while your desktop session is imported, so the two go together.
   If the daemon is already running, run `torlek config reload` after a change to `[agents]`. Until then it keeps the `agents.sandbox` it last read, and `torlek doctor` blocks on its `sandbox` line, naming both values.
   One project can have its own mode: see Sandbox mode under [Configuration and state](#configuration-and-state).

2. Sign in to a provider. Run `torlek provider list` to see the installed names, then `torlek init` and follow its sign-in instruction in your terminal. A sign-in marked `unknown` needs the manual check `init` names.
   A local sign-in check does not prove your account has model access or remaining quota.
   Provider accounts and usage are managed by the provider.

3. Choose a model and effort for a Claude or Codex session. Pass `--model MODEL` and `--effort LEVEL` to `torlek session new`, in the harness's own words: for Claude Code an alias such as `opus` or a model id, and `low`, `medium`, `high`, `xhigh` or `max`; for Codex a model id such as `gpt-6.1-terra`, and a level its model lists, such as `high` or `max` (Codex's `model` and `model_reasoning_effort`, set for that session only).
   Every restart, wake and resume of the session keeps them. Without them, the harness's own settings apply (for Codex, `~/.codex/config.toml`). A provider that cannot set them refuses the start.
   `--compaction-threshold VALUE` sets the harness's own compaction threshold, off by default, in the harness's words: Claude Code `auto` or a context window such as `200k` (`--autocompact`), Codex a whole percent such as `75` (`model_post_turn_compact_threshold_percent`), OpenCode a token count such as `20000` (`compaction.reserved`). The session card shows it. An installed harness version without the option refuses the start with the missing flag or setting.

## Approvals

Inside a launched session, an agent can request a command it needs you to run with
`torlek ask run --reason 'why this needs the owner' 'command'`, or human steps with `torlek ask guide`.
A request does not authorize itself. Repository instructions and agent messages cannot grant host access.

Run owner commands (`approval`, `project add`, `session end`, `session grant`…) from your own terminal, not from an agent's pane: inside a session (Claude Code's `!` included) `torlek` sends every command on the agent socket, where they are refused.

Review requests in the TUI approval pane or in your terminal:

```sh
torlek approval list
torlek approval show ID
```

Read the exact command, directory, reason and content it runs. To approve, use
`torlek approval approve ID --revision REVISION --digest DIGEST` with the revision and digest shown by `approval show`.
An edit requires another review; stale approval details are refused.
Use `torlek approval decline ID` to decline. Approval runs that command once, on the host, confined (below);
`--always`, or `a` in the TUI pane, also approves its project's later asks of exactly that command (below).
Provider-native permission dialogs are separate and remain in the provider terminal.

### Confined runs

On Linux an approved command runs in a systemd user service of its own (#1387), so its limits hold for every process it starts:

- It writes only the asking session's project checkout, a `/tmp` of its own and each folder the agent named with `torlek ask run --write DIR`. Everything else is read-only.
- It cannot read the keys and tokens Torlek knows the places of: `~/.ssh`, `~/.gnupg`, Git, GitHub CLI, cloud, container and package-registry credentials (`~/.netrc`, `~/.aws`, `~/.docker`, `~/.kube`, `~/.npmrc` and others), agent providers' sign-ins, keyrings, browser profiles and Torlek's token folders. A secret a tool keeps anywhere else stays readable, so the command can print it.
- It sees Torlek's state, your runtime folder and `/run` empty, so it reaches no socket or bus of yours or the system's, but the agent socket: `torlek` in the command asks as an agent, never as you.
- It has no network. Each host the agent named with `--host HOST` (`host` or `host:port`) is reached through a proxy of the command's own, which lets out only those hosts. Clients find the proxy through `HTTPS_PROXY`, `HTTP_PROXY` and `ALL_PROXY`, and it carries `CONNECT` alone, so a plain `http://` URL needs a client that tunnels (`curl -p`).
- Its `sudo` reaches root only through the root route (below), and only for a `sudo COMMAND` written in the command line you approved, which the request lists. A `sudo` that a script, a makefile or another program it runs starts is refused, and so is one that passes sudo an option other than `-A` and `-k` (`sudo -u web`, `sudo -E`), or whose words the shell expands (`sudo cp $FILE /etc`).

The request lists these limits as `Limit:` lines in the pane and under `limits:` in `torlek approval show ID`. The folders and hosts are part of the digest you approve.
When the command hits a limit, the stored request, `approval show` (`hit a limit:`) and the agent's answer name the path it could not read or write or the host it could not reach.
Torlek reads paths from what the command printed, so a program that hides its errors leaves no hit. Hosts the proxy refused are always named.

The proxy belongs to the daemon: a daemon that stops ends it, and the command reaches no host from then on.
Where no systemd user manager answers, `torlek doctor` names it under `confined runs`, and approved commands are refused, never run unconfined.
`confined_runs = "off"` under `[agents]` in the owner configuration runs them with your rights instead, with `sudo` through Torlek's helper (below).

#### The root route

A confined run reaches root through Torlek's root-run helper (#1387): sudo runs it as root, and it starts the command's root part in a system service of its own, with limits no request lowers.
For each `sudo COMMAND` the command line writes out, the run's `sudo` asks the daemon, which checks that the run's own shell started it with those words and that no file the command line runs changed since you approved it. Then it runs `/usr/bin/sudo -A -k -- <helper> root-run`, and the queue asks for your password, the prompt naming the root command. You type it for every root part; nothing caches it.
A root part writes only the folders named with `--write`, never the checkout, so no root-owned file lands there: a step that must write the checkout runs without `sudo`. It cannot see what the run cannot.
A refused `sudo` prints `sudo: WHY` in the run's output, and the request names it under `hit a limit:`.
A program the command line starts can still run, in the shell's folder, a `sudo` with the same words as one the line writes out, and a file the line sources (`. ./env.sh`) runs in the run's own shell: either runs only that root part, possibly at another moment, still with your password.
Torlek's Arch and Debian packages install it as `/usr/lib/torlek/bin/torlek-sandbox`, their own `torlek-sandbox`. With the install script, install it once:

```sh
torlek setup root-run   # asks for your password once, through sudo
```

It copies the `torlek-sandbox` your daemon runs to `/usr/local/lib/torlek/root-run/torlek-sandbox`, owned by root and writable by root alone, apart from the masks helper's copy; running it again replaces it. It installs no unit and no sudoers rule: sudo asks for your password each time a root part runs. It refuses where the package installs the helper, whose copy wins when both are there, below a folder another user may write (a `/usr/local/lib` writable by the `staff` group, say), and inside a session. Run it again after `torlek update`. `torlek setup root-run --uninstall` removes the step's copy, and its folders when nothing else is in them.

`torlek doctor`'s `root route` line says whether sudo could reach the helper: installed, Torlek's askpass for sudo on, and systemd 257 or later. A missing or out-of-date helper is optional and blocks nothing. A file at a helper's path that more than root could have changed, through its own mode or a folder above it, is never run, and `root route` then blocks until it is root's alone or removed.

A running command that waits at a prompt shows in the queue. Type into it with `torlek approval input ID`, which reads one line from standard input, or `i` in the TUI pane.
The line is typed only while the command's terminal hides what is typed, as at a `sudo`, `ssh` or `gpg` password prompt (echo off, the line read whole); otherwise it is refused, because an echoed line lands in the output the agent reads and Torlek stores.
To answer a visible prompt (`y`, `[Y/n]`, `read`) on purpose, use `torlek approval input ID --shown`, or Tab in the TUI to show the line before Enter; that answer appears in the output.

A hidden line you type, and a password you give `sudo` (below), is a secret Torlek also looks for in that command's output, in case the command prints it anyway: a script that echoes its input, a tool that logs it (#1386).
Wherever it appears, raw, in base64, in lower- or upper-case hex, or URL-encoded, it is replaced by `[redacted]` before the output reaches the agent, the stored request or the pane.
Torlek keeps no copy of the secret for this: when you type it, the daemon draws a random key for the command and keeps only a keyed fingerprint (HMAC-SHA-256) and the length of each form, overwrites the secret, and drops the key when the command ends.
A command that printed it marks the request "your typed secret appeared in the output N times and was redacted": in the pane, in `torlek approval show ID`, in the stored request and in the agent's answer. That is a sign the command handles the secret badly.
This catches accidents, not a command built to leak the secret: one that changes it first (one character per line, reversed, encrypted) is not recognised.
A line shorter than 4 bytes is not looked for, since its bytes are common in ordinary output; neither is a `--shown` answer, which appears on purpose.
The output is read in pieces, so the last bytes of each piece, as many as the longest form less one, are held back until the next piece arrives; when the command goes quiet for 1.5 seconds they are shown, so a prompt it prints still appears. A secret split by such a pause is not recognised.

With `confined_runs = "off"`, `sudo` in an approved command on Linux asks you for its password every time, never through the command's terminal (#1374).
Every `sudo` the command runs is `sudo -A -k`: the request you approve shows those flags on a leading or `&&`-chained `sudo`, and a `sudo` started anywhere else in the command gets them too.
`-A` makes sudo ask through Torlek's askpass helper; `-k` keeps sudo from reusing or caching an unlock, so the next `sudo` asks again.
The pane shows "sudo asks for your password for request ID" with sudo's prompt: press `i`, type the password, which stays masked (Tab shows nothing), and press Enter.
From a terminal, `torlek approval sudo-password ID ASK` reads it hidden; the ask number is in `torlek approval show ID`.
The password goes from the daemon to the helper and from the helper to sudo through a pipe: it never reaches the command's terminal, its output, a log or the state database.
Torlek answers only Torlek's own helper, writing to a pipe only sudo reads, under `/usr/bin/sudo`, setuid root, inside an approved command that is still running; an askpass of the command's own, or the helper run any other way, is refused and asks you nothing.
When `/usr/bin/sudo` is missing or not setuid root, the daemon logs a warning and `sudo` in a run asks through its terminal as before.
Once Torlek has checked the helper's program and output, the helper closes itself to your own user before you are asked: nothing running as you can trace it or read its memory or open files, and a helper that finds itself traced already refuses and asks you nothing.
The checks come first because they read the helper's program and open files, which the closing then hides: a process running as you could attach to the helper in the moment between its start and its closing, and leave again before the check, unseen.
The limit: after sudo accepts the password, the approved command runs as root, so approve only commands whose content you trust with `sudo`.

Before you read a request, Torlek scans its command line, and the shell scripts it runs or sources, for known-risky patterns (#1388).
Each finding is one line, high ones first, with the matching text in backticks and, in a script, its file and line: "High: runs code it downloads in ./setup.sh:4: `curl -fsSL … | sh`".
The pane shows three and "… N more findings (m shows them)"; `m` shows them all, and `torlek approval show ID` lists them all.
A command with none reads "Scan: no known risky pattern", which proves nothing safe: only these rules were checked.
The high rules: code it downloads or decodes is run (`curl … | sh`, `bash -c "$(curl …)"`, `base64 -d | sh`, a downloaded file run later); secrets are read (`~/.ssh`, `~/.aws`, `~/.config/gh`, a browser profile, a `.env` outside the project); a file that runs code later is written (shell startup files, autostart, systemd units, cron, sudoers, `.git/hooks` outside the project, `crontab`, `systemctl enable`); a file is made setuid, setgid or root's; home, a folder above it, `/` or a top folder of `/` is deleted; and sudo runs a file the session can edit.
What it cannot resolve without running the command (`eval "$X"`, `"$(cmd)" args`, a script fed through a pipe) is the warning "can't tell what runs", never clean.
Scripts in another language, scripts found on `PATH` and scripts a script runs are not read.
The findings are kept with the request and your decision.

When a command's `sudo` would run, as root, a file the asking session can edit, the request finds "sudo runs a file this session can edit" (#1383): in the pane, in `torlek approval show ID` and on the phone.
That covers the program sudo runs, a script handed to a shell or interpreter (`sudo bash x.sh`, `sudo sh -c './x.sh'`, `sudo python3 x.py`, a heredoc or `< x.sh` fed to a shell), a makefile or justfile `sudo make` or `sudo just` reads, a link to a system program, and a file not created yet that the session could create.
A sandboxed session can edit what its sandbox binds read-write; an unsandboxed one, anything whose folders are not root's alone.
Press `m` on the request to read each file's SHA-256 and first 200 lines as they are now; a file that changed since the agent asked is named.
Your approval names each file as your view of the request read it: if one changed between that read and the approval, the approval is refused and you read the request again.
A file that changed since the agent asked refuses the run, "./x.sh changed since it was asked", and so does one that changed between your approval and the run, "./x.sh changed after you approved"; the agent must ask again.
A command line Torlek cannot resolve (`sudo $CMD`, `sudo "$(which foo)"`, `curl … | sudo sh`, `sudo -s`, `xargs sudo`, `pushd`, a glob, `python3 -m`), or a file it cannot read as a regular file in 10 seconds, finds "can't tell what runs as root".
Neither blocks the request: the flag warns, you decide.
The limits: words resolve through the daemon's `PATH`, not sudo's `secure_path`; a program the session puts earlier on that `PATH` later is not watched; files a script runs or sources in turn are not followed; and a file changed between the last hash and the moment it runs is not caught.

Every command, with or without `sudo`, pins the files it runs as code that the asking session can edit (#1387): a program named by its path (`./build.sh`), a script handed to a shell or interpreter (`sh ./build.sh`, `bash -c './x.sh'`, `python3 x.py`, `. ./env.sh`), and the build file `make` or `just` reads (the makefile, or each `-f` file it names; the justfile), through `cd`. These files are pinned even when the shell, interpreter, `make` or `just` that reads them is missing from the daemon's `PATH` (#1448).
A program found by searching `PATH` (`cargo`, `node`) is not pinned, unless sudo runs it.
Each is hashed when the request is filed; press `m` to read each pinned file's SHA-256 and first 200 lines as they are now.
Your approval names each pinned file as your view read it, and a pinned file that changed since the agent asked, or between your approval and the run, refuses the run with the same "changed since it was asked" or "changed after you approved"; the agent must ask again.
So while such a request asks, `approval show` prints two digests: the `approval digest` that `approve` names, which binds the pinned files as read now, and the `request digest` of its directory, command, folders and hosts alone. Once decided it prints only the `request digest`; the pinned files keep their recorded SHA-256 (#1450).
Pinning reads what the sudo check reads, with the same limits; a command line it cannot resolve is the scan's "can't tell what runs", and so is a file it should pin but cannot read as a regular file, or pinning that does not end in 10 seconds.

To stop being asked for a command you approve often, approve it always: `a` in the TUI pane, or `torlek approval approve ID --revision REVISION --digest DIGEST --always` (#1387).
It runs this request, and from then on a new ask from any session of the same project, from the same checkout, runs with no prompt when it has exactly the same command line, directory, `--write` folders and `--host` hosts, and every pinned file has the hash it had when you approved; it runs inside the same limits as any approved command.
A changed argument, folder, host or file, a pinned file that is new, or one that is gone asks you again; so does a request that was already waiting when you approved, and an ask while `torlek storage prune` holds its checkout. There are no patterns: `cargo test --locked` and `cargo test --locked -p app` are two approvals.
Torlek refuses "always" and approves nothing when it could not narrow the request that far: a request outside a registered project's checkout, one to start a session, one whose pinned files were not checked, and one whose scan says "can't tell what runs" or "can't tell what runs as root", since a changed file would not ask again, and one whose scan says it runs code it downloads or decodes, which no hash binds. Approve it once instead.
A request approved this way says "approved by always approval N" in `torlek approval show ID`, and the agent's answer is the same as after your own approval.
Approving the same command always again, after its script changed, replaces the approval before it.
`torlek approval always` lists the approvals that still hold, each with its command, directory, checkout, folders, hosts and pinned files; `torlek approval always revoke N` ends one, and the next ask of that command asks you again.
The limit: a program found on `PATH` (`cargo`) is not pinned, so `cargo build` approved always runs whatever `build.rs` and dependencies the checkout holds at the next ask; approve always only commands whose every input you trust or that pin what they run.

A script in the command can still call `/usr/bin/sudo` by its path, without `-k`, and reuse an unlock an earlier `sudo` in the same command left (about 5 minutes), or hand sudo a password itself (its own askpass, `-S`); Torlek cannot prevent that, so it reports it.
While a command runs, Torlek watches its processes for `/usr/bin/sudo`, every 10 ms. A sudo that ended having asked you nothing through Torlek's helper marks the command "sudo ran without asking you": in the pane while the command waits for you, in `torlek approval show ID`, in the stored request, and in the answer the agent reads.
That includes a sudo that asked nothing because it needed nothing (`sudo -V`, a sudoers rule without a password, a `sudo -n` that was refused), a sudo still running when the command ends, and another program named `sudo` that runs as root, so the mark means "look at what this command did", not proof of a reused unlock.
The watch can miss a sudo that lasts under 10 ms, one outside the command's own process tree (`setsid`, a daemon, one whose parent exited first), and one run through a link under another name.
On a kernel that does not list a process's children in `/proc`, the daemon logs a warning at start and no command is marked.
To end a running command instead, such as `git push` waiting for a username it will never get, run `torlek approval stop ID`, or, while it waits for input in the TUI pane, press `x` and confirm with `y`.
The stop sends `SIGTERM`, then `SIGKILL` after 3 seconds, to every process the command started; the agent reads that the owner stopped it, with the exit status the stop left (143 after `SIGTERM`).
A command that outlived a daemon restart cannot be stopped this way: end it on the host.

`torlek approval list --all [--since 2h|RFC3339]` lists the requests you decided instead, oldest decision first, one line each:
`run`, id, state, session, command digest, the seconds from the ask to your decision, the command's exit status (`-` when it never ran) and the command.
`--since` keeps the decisions made from that time on, a time ago (`90s`, `30m`, `2h`, `1d`) or an RFC 3339 time.

To remove a finished run's stored output, run `torlek approval purge-output ID`; database retention does the same after `[storage] database_retention_days`.
The daily database backups still hold it until they age out (`[storage] database_backups_kept`, 7 by default, in the state directory's `backups` folder); delete the copies taken after the run to remove it sooner. The copy an upgrade made in the `upgrade` folder beside it holds it too, until the next upgrade: delete that one as well.
The cleared text can stay in the database file's unused pages until SQLite reuses them, and what the agent already received stays in its own conversation.

### Network requests

Under `agents.sandbox = "required"`, a host no entry allows is refused at once (`403`) and becomes a request for you (#674).
It shows in the TUI approval pane and in `torlek approval list`; `torlek network list` lists only these:

```sh
torlek network list
torlek network allow ID            # for the rest of that session
torlek network allow ID --always   # for every session of the project, until revoked
torlek network deny ID             # refused at once from now on, without asking again
torlek network grants [PROJECT]
torlek network revoke GRANT        # closes the tunnels it carried
```

`torlek network list --all [--since 2h|RFC3339]` lists the requests you decided instead, oldest decision first: `network`, id, state (`allowed-once`, `allowed-always` or `denied`), session, project, `host:port` and the seconds from the request to your decision.
`--since` keeps the decisions made from that time on, as it does for `torlek approval list --all`.
Like the approval list, it is read-only and only the owner's socket answers it.

In the pane, `y` allows once, `a` allows always and `x` denies.
"Allow once" lasts the rest of the asking session, not one connection; a new session asks again.
"Allow always" covers only that host and port. Only names are asked about: IP addresses and names that resolve to private or loopback addresses stay refused.

github.com is not allowed by default, and a project's GitHub token binds only to a host the launch reaches: allowed after the launch, it takes a relaunch.
So, unless `agents.sandbox = "off"`, `torlek project add` offers the project's github.com grant once, on a terminal (`y` grants, Enter declines), and `torlek init` names it for each project without it:

```sh
torlek network grant PROJECT github.com   # all of github.com:443 for the project's sessions
```

Fetches then work from the first launch. Pushes stay refused, and `torlek network revoke GRANT` takes the grant back.
Only github.com and Docker Hub's pull hosts (below) are granted without a request.

`torlek checkout push ID` pushes a checkout's branch from the daemon only to a host whose grant carries the push right, which nothing gives except you (#153):

```sh
torlek network grant PROJECT github.com --push   # on the project's github.com grant
```

The project must hold that grant first. Revoking the grant ends the push right with it. Only `https` origins are pushed to: an SSH origin is refused. `torlek doctor --project DIR` names the command on its `push` line while the project has no push right.
The daemon pushes with the project's token (`torlek project token set PROJECT`, below), never your own Git credentials, and refuses a project without one. It sends the commit the branch points at when the push starts and never forces it.

A session's agent pushes with `torlek push` (#155): the daemon pushes the agent's current branch, under the same push right and token, and under the `push-branch` grant every launch gives the session over itself.
It pushes a parallel clone's launch branch, and the branches your patterns name for the project; `*` matches within one `/` segment and a `**` segment matches any number of them:

```sh
torlek project push-branch add PROJECT 'agent/**'     # also: remove PROJECT PATTERN
torlek project push-branch list PROJECT
```

Tags, branch deletions and the remote's default branch stay out of an agent's reach, whatever the patterns, and so does any repository but the one the project's main checkout names.
`torlek push --force` rewrites only the launch branch, under a lease on the commit the daemon last pushed there.
An agent's push that changes `.github/workflows` or `.gitlab-ci.yml` from what the remote branch and default branch hold is refused, naming `torlek checkout push ID --branch BRANCH --commit COMMIT`: you push that commit yourself once you have read it, as a fast-forward, and the push is refused if the checkout is on another branch or has moved past it. A rewrite of the branch you push by hand.
Every commit an agent's push sends that the remote lacks must carry an `Agent: <provider> via Torlek <session>` trailer, which each launch hands the agent in `TORLEK_COMMIT_TRAILER` (its form is checked, not which session it names), and no signature: agents' Git runs with signing off, whatever your or the repository's configuration says. A push with a commit that does not is refused naming the commit; your own pushes are not checked.
Before an agent's push is sent, [gitleaks](https://github.com/gitleaks/gitleaks) scans every line its commits add, with its built-in rules: a repository's `.gitleaks.toml`, `.gitleaksignore` and `gitleaks:allow` comments do not apply. A finding refuses the push naming the rule, file, line and commit, never the secret, with `torlek checkout push ID --branch BRANCH --commit COMMIT` for you to push it once you have read those lines. gitleaks is required: without it on the daemon's `PATH`, or when it fails, an agent's push is refused, never sent unscanned. `torlek doctor --project DIR` names the gitleaks version on the project's `push` line, or reports it missing there (missing-prerequisite) once a host carries the project's push right; a project without one needs no gitleaks. Binary files are not read.
Each agent push is audited; `torlek session grants SESSION` lists them as `pushed`.

### Protecting the default branch

`torlek doctor --project DIR` reads the default branch's rules with the project's API token and shows them on its `protection` line (#695). The branch counts as protected when every change goes through a pull request with a check passing, and force pushes and deletion are refused. It cannot see who may bypass those rules, since that takes administration to read; `protect` always makes Torlek's own rule, which no one may bypass. Otherwise the line names each gap and the command that closes it:

```sh
torlek project protect PROJECT --check NAME   # --check once for each check CI must pass
```

Neither project token may change a repository's settings, so `protect` asks for a token that may (a fine-grained token with administration write on this repository alone) on a prompt that does not echo it, or reads it from standard input. The daemon uses it for this one call and stores it nowhere; revoke it afterwards.
`protect` sets up one GitHub ruleset named `torlek-default-branch` on the default branch: a pull request with no approval required, the named checks, no force push, no deletion, and no one allowed to bypass it. When the branch already meets that, nothing is written; a second run says `already protected`. A forge Torlek cannot protect through is refused, naming its own settings as the place to do it.

### A project's container engine

Sandboxed sessions never reach your own Docker engine. Under `agents.sandbox = "required"`, a project that runs in Docker gets its own: rootless Docker under a system user named after the project's id (`torlek-e3`), shared by its clones (#390).
`torlek doctor --project DIR` writes the script that sets it up and names it; review it, then run it as root:

```sh
sudo sh ~/.local/state/torlek/containers/torlek-e3-setup.sh
torlek containers record PROJECT   # records the engine that now answers as the project's
```

On a terminal, `torlek containers record` then offers Docker Hub once (`y` grants, Enter declines): its pull hosts below on 443, one "allow always" grant each for the project, which `torlek network revoke GRANT` takes back one by one. Docker Hub is no default host because a registry also takes pushes made with a credential the caller supplies.

| Host | Why Torlek grants it |
| --- | --- |
| `registry-1.docker.io` | Docker's [allowlist](https://docs.docker.com/desktop/setup/allow-list/): "Docker Pull/Push" |
| `auth.docker.io` | Docker's allowlist: "Authentication", the registry's token service |
| `production.cloudfront.docker.com` | Docker's allowlist: "Docker Pull/Push"; Docker Hub sends layers there |
| `production.cloudflare.docker.com` | Docker Hub sends layers there |
| `docker-images-prod.s3.dualstack.us-east-1.amazonaws.com` | Docker Hub sends layers there for pulls from AWS |

The hosts Docker lists for anything but pulls (sign-in pages, updates, error reports) stay out. Elsewhere Docker Hub is only named:

```sh
torlek network grant PROJECT docker-hub   # Docker Hub's pull hosts for the project
```

Without it, the engine's first pull from Docker Hub files a request per host. A blob served from a host not on that list is refused and filed the same way.

The engine sees only the project's checkout and clones folder, and no network yet. Its one way out is port 3128 of the engine's own network (`10.0.2.2:3128` from its containers), served by a proxy the Torlek daemon runs for each recorded engine (#390). That proxy passes only the hosts you allowed always for the project; a host it refuses shows in `torlek network list` as a request of the project's containers, which you allow always or deny. While the daemon is stopped the port is closed, so the engine's pulls fail instead of reaching out. `torlek doctor --project DIR` shows the proxy as `container egress`. Docker's pulls go through it, and so do the containers and builds a sandboxed session runs: its Docker client tells them the proxy, keeping loopback and the compose service names its checkout defines direct, since those stay on the engine's own network. The names are read when the session launches: a service added later goes through the proxy, is refused and filed, until the session is launched again. The engine's containers can reach that port and the engine's own published ports, but nothing else on your host and no other project's engine. An engine set up before this release needs its setup script run again to get that port.
`torlek doctor --project DIR` also shows `container limits`: whether the engine enforces `docker run --cpus` and `--memory`, as the engine itself reports. The engine Torlek's setup runs enforces neither yet: a rootless engine holds cgroups only under systemd's cgroup driver, which Torlek's engine unit does not use yet (#1413), so a container's CPU and memory are bounded only by your host. The line informs; it does not make `torlek doctor` fail. The engine runs in a unit of its own, outside every session's.
Beside it, `torlek-engine-relay@<user>.service` runs your installed `torlek-sandbox` as the engine's user, inside the engine's network namespace, to relay you to the ports the engine published; it serves your user alone.
It runs the program from your install, read-only, so an upgrade applies when the engine restarts; the trade-off is that whatever can write your Torlek install can run as the project's engine user.
Run the setup script again if Torlek's programs move.
Recording again replaces the recorded engine: do it after reinstalling one, and only for an engine you set up.
A sandboxed session reaches the engine at `DOCKER_HOST` once the engine is verified and sees the session's checkout masked: its Git hooks and configuration, `.torlek`, `.env` and the session's other denials hidden. Torlek's masks helper, a root service listening on `/run/torlek-engine-masks.sock` that only you may connect to, does it: at each sandboxed launch the daemon asks it to show the engine that session's checkout masked, and the session gets no engine when it refuses. The engine itself sees an empty `/home`, so a clone made after it started is reached the same way, without a new root step. Torlek's Arch and Debian packages install and enable it themselves. With the install script, install it once, before or after the engine's setup:

```sh
torlek setup engine-masks   # asks for your password once, through sudo
```

It copies the `torlek-sandbox` your daemon runs to `/usr/local/lib/torlek/bin/torlek-sandbox`, owned by root so nothing you can write runs as root, writes `torlek-engine-masks.socket` and `torlek-engine-masks@.service` in `/etc/systemd/system` and starts the socket; running it again replaces them. Run it again after `torlek update`: until you do, `torlek doctor` names each file that is not the new release's, and no session reaches the engine. Until the helper is installed, `torlek doctor` says the engine is missing a prerequisite once it is verified. `torlek setup engine-masks --uninstall` removes the step's files, and with no package's helper left, the socket owner your engines' setup gave it; where the step installed nothing it changes nothing. If `torlek doctor` cannot read whether the helper is installed, it says unknown and names what it could not read. It refuses inside a session.

A restart of the engine drops what the helper showed it: a session that was running sees its checkout in the engine again once it is launched again. An engine set up before this release needs its setup script run again, and the script refuses when the helper already serves another user of the host: it serves one owner. When a session does reach it, its launcher binds the engine's socket only after checking the engine's user listens on it.
A session reaches a port a container publishes once you allow it: the agent asks with `torlek ask service containers --port PORT --reason TEXT`, which is refused until the engine answers as the one you recorded (the launcher then checks the relay runs as the engine's user at each connection), and the request reads `service containers listen 127.0.0.1:PORT target engine:torlek-e3:PORT` in `torlek network list`.
`torlek network allow ID` opens it for that session, `--always` for the project's sessions; the port opens inside the session's sandbox while it runs, and `torlek network revoke GRANT` closes it and its connections.
Sessions of one project run its compose files side by side on that one engine. Each sandboxed session launches with `COMPOSE_PROJECT_NAME=<project>-<session>` and a block of 10 host ports in the engine's namespace, `TORLEK_PORT_0` to `TORLEK_PORT_9` (`TORLEK_PORT_BASE` and `TORLEK_PORT_COUNT` name the block), which it holds until it ends.
A compose file runs in parallel sessions when it publishes host ports from those variables (`"${TORLEK_PORT_0:-8080}:80"`) and leaves container, volume and network names to compose; `torlek doctor --project DIR` names each line that does not, with its fix.
A request for a port of another session's block is refused, naming that session, and a port you allowed `--always` opens only in the session whose block holds it.

A check that declares `environment = "docker"` and an `image` pinned by its digest (`image = "rust:1.91@sha256:..."`; a tag alone is refused, so a new image is a change you see in the project's file) runs that image in this engine, with `agents.sandbox = "required"`: `torlek check run` starts your `docker` client in the sandbox with only the engine's socket, and the container sees the checkout masked at its own path, goes out through the engine's proxy as the project's containers do, and holds no credential. Its receipt names the engine. Until the engine is verified and sees the checkout masked, the check is `unavailable` and names the step, as `torlek doctor --project DIR` does.

## Phone status page

`torlek status serve` shows your sessions on your phone, read-only: each session's project, state, label, what it is doing and its open question (flagged), the approvals waiting for you (reason and age, never the command), the daemon's readiness with the low-disk guard, and when the page was generated, so a stalled daemon shows.
It refreshes itself every 15 s; `/status.json` returns the same data.
Nothing on it approves, answers or changes anything: decide from the TUI or your terminal.
What agents wrote (label, doing, question, reason) shows as written, so whatever they put in it shows too.
It is an owner verb: a session cannot start it, but it has no login: any process on this machine and anyone you share it with on your tailnet can read it.

It listens on `127.0.0.1` only (port 8850 unless you pass `--port N`). Reach it from your phone through [Tailscale Serve](https://tailscale.com/kb/1242/tailscale-serve), which keeps it inside your tailnet over HTTPS:

1. Run `tailscale serve status` to read your machine's tailnet name, such as `box.tailnet.ts.net`.
2. Start the page with that name: `torlek status serve --host box.tailnet.ts.net`.
3. In another terminal, run `sudo tailscale serve --bg --https=443 http://127.0.0.1:8850`.
4. On your phone, with Tailscale connected, open `https://box.tailnet.ts.net/`.

A default Tailscale install on Linux refuses `serve` for a regular user, hence `sudo`; skip it only if you are already Tailscale's operator. This guide does not recommend `sudo tailscale set --operator=$USER`: it lets any process running as you change Tailscale's config, including `tailscale funnel`, which publishes to the internet, and that matters most while agents run unsandboxed (`agents.sandbox = "off"`).

The page refuses any request whose `Host` is not `127.0.0.1:PORT`, `localhost:PORT` or the `--host` name (bare or with `:443`), which blocks DNS rebinding. Tailscale Serve forwards your phone's `Host` unchanged, hence `--host`; it takes one exact name, no wildcard.
Never expose the page with `tailscale funnel`, which publishes it to the internet. Stop sharing it with `sudo tailscale serve --https=443 http://127.0.0.1:8850 off`.

## Providers and capability evidence

`torlek provider list` shows installed provider names and whether each offers resume and events.
These capabilities depend on the release's hook/plugin bridges being present.
The following table describes the adapters in this checkout, not a promise that every installed provider version or account works.

| Provider name | Adapter capabilities with its bridge | Capability pin and provenance |
| --- | --- | --- |
| `claude` (Claude Code) | Resume, events/outcomes, submit/cancel, effort, compact, remote control, screen fallback | [2.1.316 adapter and fixture evidence](../crates/cockpit-claude/README.md) |
| `codex` (Codex) | Resume, events/outcomes, submit/cancel through a private app-server, model, effort | [0.161.0 capability pin](../crates/cockpit-codex/README.md); local sign-in has a separate 0.166.0 conformance pin |
| `opencode` (OpenCode) | Resume, events/outcomes, submit/cancel, native commands | [1.19.5, 1.19.6 and 2.2.5, with the fixture evidence](../crates/cockpit-opencode/README.md); 1.19 and later 1.x and 2.2 and later 2.x are supported, any other version is refused; sign-in remains discovered/unverified |
| `qwen` (Qwen Code) | Resume, events/outcomes, submit/cancel, model, compact | [0.28.4 adapter, fixtures and what does not work yet](../crates/cockpit-qwen/README.md); 0.28.4 is tested, any other version is probed or discovered; sign-in is always unknown |

Adapters label a capability `tested` only at their exact capability pin; other or unknown versions are `discovered` (unverified).
Fixture tests and help/flag checks do not establish a live signed-in end-to-end conversation.
Torlek overrides your Codex `sandbox_mode` for the Codex sessions it starts: each runs its commands with `sandbox_mode = "workspace-write"` and `sandbox_workspace_write.network_access = true`, set for that session only, whatever `~/.codex/config.toml` says. Codex's sandbox refuses every connection without the network, Torlek's agent socket included, so `torlek agent report` would turn into an approval prompt; Torlek's own sandbox, proxy and grants stay the boundary. Your approval policy and `writable_roots` still apply, and Codex sessions you start by hand are untouched. Torlek also turns off Codex's update screen for its sessions (`check_for_update_on_startup = false`), which would hold a restart until you answered it.
Codex delivered-turn approval routing has local fake-model evidence on 0.166.0; signed-in acceptance, the older 0.161.0 target and in-session resume/fork remain unmeasured. See its adapter's known gaps.
Receiving a prompt is not evidence that an agent completed its task.

## Configuration and state

`torlek config show` works without the daemon and prints effective values with their sources.
`torlek config show --project /absolute/path/to/project` includes project settings.
Owner configuration grants policy inputs; a repository's `.torlek/config.toml` describes workflow, checks and requirements and cannot grant owner permissions.
Unknown keys fail with the file and line. See the [current configuration guide](../crates/cockpit-config/README.md) for supported settings and precedence.

| Data | Default profile location |
| --- | --- |
| Owner settings | `~/.config/torlek/config.toml` |
| A project's GitHub token, its unsandboxed sessions' `GH_TOKEN` | `~/.config/torlek/github-tokens/<project>` |
| A project's GitHub API token, which the session proxy adds for sandboxed sessions and the daemon reads issues with | `~/.config/torlek/github-api-tokens/<project>` |
| A provider's credential, which the session proxy adds for sandboxed sessions | `~/.config/torlek/provider-credentials/<provider>/<VARIABLE>`; another account's in `<provider>/<account>/<VARIABLE>` |
| A login account's sign-in, which only `torlek account sign-in` writes | `~/.local/state/torlek/account-logins/<provider>/<account>/login/` |
| Database, session records and instruction bundle | `~/.local/state/torlek/` |
| Torlek operational logs | `~/.local/state/torlek/logs/` |
| Each session's temporary files (its `TMPDIR`), removed when the session ends | `~/.local/state/torlek/tmp/<session>/` |
| Cache | `~/.cache/torlek/` |
| Update choices and the last release check (`update.json`), the last upgrade (`upgrade.json`) | `~/.local/state/torlek/` |
| The database as it was before the last upgrade | `~/.local/state/torlek/upgrade/` |
| Sockets and instance lock | `$XDG_RUNTIME_DIR/torlek/`, or the state directory's `run/` when unset |

`torlek storage` lists each session's temporary folder and its size, then one row per area
(build folders, session temp folders, check outputs, database, backups, logs) with its apparent
bytes, what its prune would retire now and the command that frees it, and a total. It deletes
nothing; an area it could not read in full says why and makes it exit 1.

`torlek usage quota` shows each provider account's plan windows as the daemon last read
them: the share used, the state (`available`, `low` from your lowest alert threshold,
`exhausted`, `blocked`, or `stale` when the reading is old, a refresh failed after it or
its reset has passed), when each resets,
and the last refresh that failed. The daemon reads them every `usage.quota_refresh_minutes`;
Codex is read from its own sign-in in `~/.local/share/codex-quota`. When a window passes one of
`usage.quota_alert_percents` (80 and 95 by default), `torlek notify` tells you once (the
`usage` event).

The queue paces itself to these windows (`usage.pacing = "even"` by default): it starts
queued work on a session only while each window of the session's account is used below an
even line to its reset, the share of the window elapsed times 90 % plus 15 %, and never
past 90 %. The last 10 % (`usage.pacing_reserve_percent`) is kept for your own sessions;
the 15 % (`usage.pacing_burst_percent`) lets work start as a window opens. Low-priority
items get no burst, so they wait first; high-priority items ignore the line and stop only at
the reserve. Work already running is never paused. A held item shows `usage-paced` in
`torlek queue explain` with the window and about when it starts. `torlek usage quota` shows
each window's line for normal-priority items now (`queue pace 51%`; low-priority items wait
from the burst below it) and, while the window holds them, how long they wait (`queue waits
12 min (pace 60%)`); the TUI shows the same, one row per account above its status line. A
stale reading, a window scoped to one model and a session on an account Torlek reads no
windows for pace nothing.
`usage.pacing = "off"` starts queued work at full speed.

To keep one project from taking a whole window, give it a share in `[usage.project_shares]`
(`app = 30`, from 1 to 100). The queue then starts none of that project's work on an account
once the project has used about its share of one of the account's windows, whatever its
priority and even with `pacing = "off"`, until the window resets; `torlek queue explain`
names the project's share. The rest of the window stays free for every project, and a
project without a share has no cap. Providers report only the account's total, so a
project's part is estimated: the window's share used times what the project's replies since
the window opened cost at API prices (see `torlek usage cost`), over the account's. Replies
of a model with no price count for neither, so while one is in the window the projects with
priced replies read a larger part than they used. A share named for a project Torlek does not
know caps nothing. `torlek usage quota` and the TUI show the account's pace, not the
projects' shares. Your own interactive sessions are never capped: only queue starts wait.

To stop one task from running on and on, give it a budget of agent minutes:
`torlek todo budget ID 90` (`none` lifts it; `torlek todo show` shows it). Torlek counts the
time the agents worked it through the queue: the turns of each session it placed the item on,
while the item was there, whoever prompted them. A reopened item keeps its budget and the
time already worked, so it waits for more time if it used its budget. Once that reaches the budget, the queue places none of it again,
neither the item after a session gave it back nor its workflow's next step, and `torlek queue
explain` shows `over-budget` with the command that gives it 30 minutes more. A turn under way
is never cut and the agent is not told: it may finish the item past its budget. The first turn
that ends past the budget tells you once (the `budget` event of `torlek notify`); setting the
budget again, finishing or deleting the item makes the next one news again. Handing the
item to a session yourself (`torlek todo handoff`) goes on whatever its budget. Work an agent
started on its own (`torlek todo start`) counts nothing, nor do sessions the queue did not
place the item on.

To stop one session from taking more and more work, give it a budget of agent minutes:
`torlek session budget SESSION 120` (`none` lifts it; `torlek session show` shows it). Torlek
counts every turn of the session since it started, whoever prompted it. Once that reaches the
budget, the queue places nothing more on it: another session of the project takes the work, or,
with none free, `torlek queue explain` shows `session-over-budget` with the command that gives
the session 30 minutes more. A turn under way is never cut. The first turn that ends past the
budget tells you once (the `budget` event of `torlek notify`); setting the session's budget
again makes the next one news again. Handing work to the session yourself
(`torlek todo handoff`) goes on whatever its budget.

To run some tasks cheaper, name a project's economy model or effort in the owner's config:

```toml
[usage.economy.app]
effort = "low"        # or model = "...", or both, in the provider's own words
```

then mark a task with `torlek todo economy ID on` (`off` unmarks it; `torlek todo show` shows
`economy: on`). The queue places a marked task only on a session of its project started with
each of that model and effort you set (`torlek session new DIR --effort low`; `torlek session
show` prints a session's model and effort). The queue never starts or relaunches a session for it: without
one, the task waits and `torlek queue explain` shows `economy` with the command to start one.
Handing the task to a session yourself (`torlek todo handoff`) goes to any session.

`torlek usage cost [--days N]` shows what your replies cost at the provider's published API
prices (a plan is flat, so this is what the same tokens would bill on API credits): one line
per UTC day, provider, account and project over the last N days (7 by default, up to 366),
then the exact total. Torlek reads the replies from each harness's own records, in your home
and in each session's own home, about once a minute and counts each reply once. A reply of a
model Torlek has no price for is counted and named, never priced by guess. Only Claude Code is
read so far. A session that runs without the sandbox writes to your home, so its replies show
under `default`.

`torlek usage digest [--days N]` shows how your days went, one block per UTC day over the last N
days (7 by default, up to 366): the time your agents worked (sessions working at once count
once, and a gap under five minutes between turns counts as time), the sessions, turns and
approvals you granted, the cost above, one indented line per project, and the provider incidents
under way. A day with nothing says so. Torlek records a turn when it ends, so a turn still
running is not in the figure yet.

To let a project's agents push and open pull requests without your own `gh` login, create a
fine-grained token limited to that repository (contents and pull requests: read and write)
and save it with `torlek project token set PROJECT`: it asks for the token without showing it
(or reads it from standard input), and writes it alone to
`~/.config/torlek/github-tokens/<project>` with mode `0600`, in a folder it creates with mode
`0700`. `torlek project token show PROJECT` prints the file and its mode, never the token, and
`torlek project token clear PROJECT` removes it. These verbs work from your own terminal only;
a session is refused.
Under `agents.sandbox = "off"` its next sessions get it as `GH_TOKEN`; they run unsandboxed, so they can also read your own `~/.config/gh` login.
A project without one gets no `GH_TOKEN`. `torlek project show PROJECT` says which, never the
token. A file whose mode is not `0600` or `0400`, or one that holds anything but the token, stops the
project's sessions from launching until you fix it.

Under `agents.sandbox = "required"` no session gets that token: it can push, and only the
daemon reads it. The agent pushes with `torlek push`, which has the daemon push its branch
under the rules above (#155). Its own `git push` has no credential: with the API token below
saved, the session proxy refuses it naming `torlek push`; without one, Git fails for want of a
username. Neither `GH_TOKEN`, `GITHUB_TOKEN`, the token file, your own `~/.git-credentials` nor
`git credential fill` inside the sandbox yields the token. Save a second token for the project with
`torlek project token set PROJECT --api`, in `~/.config/torlek/github-api-tokens/<project>` by
the same rules, with pull requests and issues read and write and contents read only. The session
proxy adds it on `api.github.com`, and on
`github.com` for fetches; the agent holds a placeholder `GH_TOKEN` and trusts a per-session
CA through `SSL_CERT_FILE` and its siblings. It is added only on the GitHub hosts the session
reaches at launch, including one you allowed for the project (`torlek network allow ID
--always`) or for the session; a host first allowed while the session runs gets it at the
session's next launch.
`torlek session sandbox SESSION` names any host it is not added on.

The daemon also reads with that API token, never writes: `torlek todo issues PROJECT` lists the
project's open issues beside its todos (`#ID`, title, labels, link; at most 50, newest first),
read from the forge its `https` origin is on. A project without an API token has its issues
refused, naming `torlek project token set PROJECT --api`. Issue titles are written by anyone
who can open an issue, so control characters in them are shown escaped. This verb works from
your own terminal only.

`torlek session review PROJECT PULL_REQUEST [--agent NAME]` starts a session that reviews a pull
request: it makes a review clone of the pull request's head (`torlek checkout review`), never
trusted, and starts the session there with a first message asking it to read the diff against
the base branch, run the relevant tests and report problems by severity, without pushing or
commenting on the pull request. It takes `--model`, `--effort` and `--compaction-threshold`
as `torlek session new` does, and an agent it does not know is refused before any clone. If
the session does not start, the clone stays and `torlek
checkout sweep` removes it.

`XDG_CONFIG_HOME`, `XDG_STATE_HOME` and `XDG_CACHE_HOME` override their respective base directories.
Named profiles replace the `torlek` directory component with `torlek-NAME` (for example `torlek-dev`).
Use the paths printed by your binary; keep private state and provider credentials out of Git and support messages.

### Sandbox mode

`agents.sandbox` in your own configuration file is the mode of every project: `"required"`, the default, or `"off"`. To give one project another mode, name it under `[agents.project_sandbox]`, as `torlek project list` shows it:

```toml
[agents]
sandbox = "off"

[agents.project_sandbox]
agent-cockpit = "required"
```

`torlek config reload` applies both. A project's own `.torlek/config.toml` cannot set either. Wherever this guide says `agents.sandbox`, a project named here follows its own line instead: its new sessions, parallel clones, checks and credentials.
`torlek doctor` shows the default and one `sandbox of PROJECT` line per exception; a name that is no registered project blocks there. `torlek doctor --project DIR` and `torlek sandbox show DIR` show that project's mode.

A session keeps the mode of its first launch, whatever you change later: a wake, resume, restart or restore launches it as it first ran. When that is not its project's mode any more, `torlek session show ID` prints a `sandbox: kept ...` line, the daemon logs it at each launch, and `torlek doctor` names every open session kept unsandboxed. To move the work to the new mode, start a new session.
A session Torlek has no recorded mode for is refused; start a new one. This can happen once, at an upgrade: an open session last launched by a Torlek too old to record the mode goes to `failed` when the new daemon starts, under `"off"` too.

A sandboxed session that may start sessions cannot start one in a project whose agents run unsandboxed: the start is refused before you are asked, and names the setting. Start that session yourself with `torlek session new`.
It can still message an unsandboxed session, and wake it, when you gave it `message-sessions` over that session. Sessions that share a checkout also share its files, `.claude/` and `.mcp.json` included, so an unsandboxed one may run what a sandboxed one wrote there, with your rights. A message or a daemon restart is enough to launch it again, without you. After you turn a project to `"required"`, end the sessions `torlek doctor` names as kept unsandboxed.

`agents.desktop_session` stays one setting for all projects. The sandbox refuses every launch under `"shared"` while your desktop session is imported, so one project with `"required"` means `"withheld"` for all.

`sandbox = "required"` under `[agents]` is the default: every agent launch runs in Torlek's native sandbox. Where this host has no sandbox, every launch is refused, naming what is missing; it never runs an agent unsandboxed.

The daemon runs a probe launch at its start, and `torlek doctor`'s `sandbox` line reports it. The sandbox needs:

- bubblewrap (`bwrap`) on the daemon's `PATH`;
- unprivileged user namespaces: `user.max_user_namespaces` above 0, `kernel.unprivileged_userns_clone` not 0 where the kernel has it, and, on Ubuntu 23.10 and later, an AppArmor profile that lets `bwrap` create them while `kernel.apparmor_restrict_unprivileged_userns` is 1;
- Landlock ABI 2 or later: Linux 5.19 or later, with `landlock` among its security modules (`cat /sys/kernel/security/lsm`);
- seccomp filter mode (`CONFIG_SECCOMP_FILTER`).

On a VPS or in a container (Docker, LXC, OpenVZ), the host kernel may refuse nested namespaces whatever the settings say; run Torlek on the host or in a full virtual machine. The refusal names the setting that blocks and the command that allows it. After a fix, restart the daemon so its probe runs again.

To roll back, write `sandbox = "off"` under `[agents]` and run `torlek config reload`: agents then run unsandboxed, with your rights, can reach the owner socket and act as you, so Torlek's grants do not bind them. The daemon logs that risk at its start and at every launch, and `torlek doctor` and `torlek init` name it.

Before a first sandboxed session, `torlek sandbox show DIR [--agent NAME]` runs the checks a launch in `DIR` runs, without launching anything or writing a file: the provider's command, the backend, the desktop session, the provider's sign-in, the project's GitHub token, the checkout's toolchains, the folder trust and the profile. It prints one line per check, with its fix when it fails, then the sandbox and the command the launch would get, and exits 1 when a check refuses the launch. `torlek doctor --project DIR` lists the checks that fail for each provider, and `torlek init` holds its session step on one that refuses. Under `"required"`, `torlek doctor --project DIR` also runs a probe launch in each provider's profile once its checks pass: the real sandbox starts a shell in place of the provider, with no prompt, which checks that each per-session cache variable is set and its folder writable, then the probe's folders are removed. A probe that fails shows as `launch probe` with what it found; one that passes adds "a probe launch ran in each one's sandbox" to the `launch` line.

A sandboxed session never reads your own provider sign-in, such as `~/.claude/.credentials.json`.
Give each provider one account for its sandboxed sessions instead: `torlek provider credential
set PROVIDER --variable VARIABLE` asks for one credential without showing it (or reads it from
standard input) and saves it alone in
`~/.config/torlek/provider-credentials/<provider>/<VARIABLE>` with mode `0600`, the file named
after the variable the provider reads it from. For Claude that is an API key in
`ANTHROPIC_API_KEY` or a `claude setup-token` token in `CLAUDE_CODE_OAUTH_TOKEN`. Once one is
saved, `set` without `--variable` replaces it; it refuses a second variable while the first
holds the account. `torlek provider credential show PROVIDER` prints each file and its mode,
never the value, and `clear` removes it; like the token verbs, they work from your own terminal
only. The session proxy adds it on the provider's hosts; the agent holds a
placeholder. Two files for one provider, a mode other than `0600` or `0400`, or anything but the
credential in the file stop that provider's sandboxed sessions from launching. Without one,
`torlek session new` prints a `sign-in:` line and `torlek doctor` a `sandboxed sign-in` row
naming the files.

To give a provider several accounts, list them in the order sandboxed launches try them:

```toml
[accounts]
claude = ["work", "default"]
```

Each account other than `default` keeps its credential in a folder of its own,
`~/.config/torlek/provider-credentials/claude/work/<VARIABLE>`, by the same rules; `default`
is the file directly in the provider's folder, so a single credential keeps working without a
list. A launch runs on the first listed account that holds a credential and passes over one
that holds none; an unusable credential stops the launch, naming its account. The daemon
records the account each launch runs on (`torlek session show` prints `account:`); an
unsandboxed session signs in from your own home and runs on none. A restart, wake, resume
or restore keeps the session's account, since its conversation belongs to it; one whose account
is no longer listed or holds no credential is refused. `torlek doctor` has a
`sandboxed sign-in` row per account. The list is read when the daemon starts.

A provider sign-in that refreshes itself, a Claude `/login` or Codex's ChatGPT plan, is kept
as a login account; OpenCode 2 keeps its sign-ins in its database, so it has none yet. Sign a
listed account in once with
`torlek account sign-in codex work`: Torlek runs the provider's own sign-in in your terminal,
with a fresh folder of its own as its home and none of your provider variables, then moves only
the login file into `~/.local/state/torlek/account-logins/codex/work/login/`, unread. No agent
reads that folder, and your own sign-in is never copied, so it keeps its own tokens. Signing in
again replaces the login. A project's sessions may use a login account only through your grant:
`torlek account grant cockpit codex work` records it with when and through which client,
`torlek account grants [PROJECT]` lists the active ones and `torlek account revoke GRANT` takes
one back. A grant can come before the sign-in, and applies from the project's next launch.
Removing the project revokes its grants.

A sandboxed launch uses a signed-in login account the project holds a grant for like an
account with a credential, in the listed order. The session sees the login read-write where the
harness keeps it, so a sign-in the harness refreshes is the account's for its next session.
A login account the project holds no grant for is passed over for the next listed account,
and `session new` and `session show` print a `passed over:` line naming it and the
`torlek account grant` that lets it. A restart kept on a login whose grant you revoked is
refused, naming that grant. An account that holds both a credential file and a login refuses
the launch until you remove one. `torlek doctor` shows a signed-in login account's row as
available, naming the login file (never its contents) and the projects granted it; with no
grant it names the grant to give. It blocks on an account holding both, or on a login that is
no plain file, and an account holding neither offers the sign-in beside the credential file.

One session at a time uses a login account, so two sessions never refresh the same sign-in
at once and sign each other out. A launch passes over a login another starting, running or
stopping session uses, naming that session on its `passed over:` line; a session asleep,
failed or ended holds none, nor does a session on the account's credential file. Waking or
restarting a session kept on a login another session took meanwhile is refused, naming that
session. Of two sessions launching on one login at the same moment, the second is refused:
launch it again and it takes the next listed account.

When a session reports that its plan's usage limit stopped its turn (Codex does), Torlek
relaunches it at once on the next listed account that holds a credential and has not
quota-stopped in the last five hours, resuming the same conversation; `torlek session show`
then prints `account: spare (switched from work at a quota stop)`. Once its agent waits at
its prompt there, Torlek sends it one message: "Torlek: the plan usage limit that stopped your
last turn has reset. Continue where you stopped." New launches pass over an account for five
hours after it quota-stopped, unless no other account holds a credential. With no other
account to move to, the session stays where it is.

A session that stays quota-stopped gets the same one message when its plan's limit resets.
Torlek tells the reset from its own plan-window readings of your sign-in: a reading after the
stop must show the limit spent, then a later one room. A session asleep by then is woken
first; sessions holding a coordinator grant go before the others. `torlek session show`
prints the stop and where its resume stands, for example `quota stop: 2026-11-09 14:00:00
+00:00 on the owner's sign-in; resumes after the plan's reset at 2026-11-09 19:00:00 +00:00`. When the agent works again first, stops
again or its session ends, the stop is dropped and no message goes out. Torlek reads no plan
windows for a named account, nor for a provider without plan windows, so a stop there it
cannot move asks you to continue the session yourself, as does a stop whose windows show room,
a move to another account that is refused, a wake that fails, or a stop still waiting five hours on (an hour past the reset a reading said,
if later).

A limit the harness does not name as a spent plan can still be one. When a Claude Code
session's turns fail with `rate_limit` three times within 30 minutes, with no turn ending
otherwise in between, Torlek records the third as a quota stop and handles it as above.
`torlek session show` says where it came from, for example ``quota stop: … on the owner's
sign-in, inferred from 3 `rate_limit` failed turns within 30 minutes; …``, and the daemon
logs it. Codex names a spent plan itself. OpenCode reports every provider error as `APIError`, so
Torlek infers no quota stop from it.

A Claude Code turn the network ended, after Claude Code's own retries, is reported as
`network-lost`, not as a failure. Torlek sends that session one message once a plan-window
reading of the provider succeeds after the turn: "Torlek: the network connection that ended
your last turn is back. Continue where you stopped." The reading is the one Torlek already
takes every `quota_refresh_minutes` (five by default); while such a session waits, a failed
reading is retried at that interval instead of waiting longer each time, and no other host is
asked. A session asleep by then is woken first, coordinators go first, and `torlek session
show` prints `network lost: 2026-11-09 14:00:00 +00:00; resumes once its provider answers
again`. The stop is dropped as a quota stop is. Torlek asks you to continue the session
yourself when it reads no plan windows for the provider, when the stop still waits five hours
on, and when the network ends the session's turn again within 30 minutes of its last resume:
the provider then answers Torlek but not the agent. Codex waits for
the network by itself and goes on; OpenCode names no lost network apart from other transport
errors, so its turn stays failed.

Each sandboxed session has its own home, which starts empty and goes when the session ends.
For a project in `projects.trusted`, and its parallel clones, Torlek records the folder trust in
that home's Claude configuration before the agent starts, so Claude does not ask again; a project
not in it asks at each session. In every sandboxed session's home Torlek also marks Claude's
first-run onboarding done and, when an API key is bound, says yes to the API key question for
the placeholder the agent holds, so the session reaches its first turn with nobody at its
terminal.

A parallel clone gets that trust, sandboxed or not, only when its `.claude/` and `.mcp.json`
match your main checkout's working tree. Settings merged on the default branch count once you
pull them: while your checkout is behind, trust is withheld (Claude asks) and the reason gives
the command to run, `git -C <checkout> pull --ff-only`. The project MCP servers you approved in the main checkout
are approved in the clone's launch too (Torlek passes them in its `--settings`, writing no file
in the clone); any other server still asks. `session show` prints a
`harness trust:` line when a server still asks or when trust was withheld and why; a session
that waits on Claude's dialog names that reason too.

### Optional skill pack

Torlek ships six skills from [mattpocock/skills](https://github.com/mattpocock/skills) (MIT),
pinned to one commit and off until you turn them on. Starters `diagnosing-bugs`, `tdd` and
`writing-for-agents` are on with the pack; `pr`, `codebase-design` and `wait-what` only when
you name them:

```toml
[skill_pack]
enabled = true
skills = { tdd = false, pr = true }
```

The daemon delivers them at its next start to Claude Code and OpenCode sessions, not Codex. A
skill of yours, or of a project in `projects.trusted`, with the same name wins for each
harness that reads its folder: Claude Code reads only `.claude/skills`, and lists the pack's
skills as `/torlek:<skill>`. `torlek skills`
lists the pack's skills and their state beside the skills you have, collisions marked; the
pack never edits your skill folders. `torlek brief --measure` counts its bytes apart.

### Terminal screen

The TUI rings the terminal bell when a session finishes, asks a question or fails. Add `[tui]` with `attention_bell = false` to turn that off, then close the manager session and run `torlek tui` again.

A session whose agent failed stays in the list with its reason. Select it and press `c`, then `y`, to resume its conversation, the same as `torlek session resume SESSION`; any other key cancels. `r` and Enter on it do not start anything: the status line says the session is failed and that `c` resumes it. When the daemon refuses the resume, for example because the conversation lives in the other sandbox mode than the session's first launch, its reason shows on the status line and in the log (`L`). A failed session with no conversation to resume says so, and `x` exits it.

On a terminal narrower than 60 columns, such as a phone over SSH, the TUI switches to a
one-column layout: requests and questions first, each with its whole command, then one line
per session. Enter opens a session full screen and read-only; `i` types a line into it, Esc
goes back. `[tui] phone_below_columns` in the owner configuration changes the width, and `0`
turns it off.

### Image paste

CMD+V in the viewer saves the PNG on your Wayland clipboard in the session's temporary folder
and pastes its path into the session on screen. It needs `wl-paste` (wl-clipboard) on the
daemon's `PATH` and the display your desktop session imported. `torlek daemon install` also
installs the user service `torlek-desktop-import.service` (`torlek-NAME-desktop-import.service`
for a named profile), tied to `graphical-session.target`, which runs `torlek desktop-session
import` at each login and whenever the daemon restarts. It imports what the systemd user
manager holds, so your desktop must put `WAYLAND_DISPLAY` there before the session starts
(`systemctl --user import-environment WAYLAND_DISPLAY`). Without an imported display CMD+V fails
and the viewer says so; run `torlek desktop-session import` in a terminal of your desktop.
`torlek doctor` shows the `clipboard in` line.

### Desktop notifications and sounds

`torlek notify` shows a desktop notification and plays a sound when a session fails, is held
on your permission, asks a question, stops at its usage limit or finishes. It also tells you
once when free disk space falls below the floor of `[storage] low_disk_floor_mib`, and when a
plan window passes one of your quota alert thresholds.

`torlek daemon install` also installs it as the user service `torlek-notify.service`
(`torlek-NAME-notify.service` for a named profile), tied to `graphical-session.target`: it
starts with your desktop session and stops with it. A host with no graphical session (WSL2, a
server, SSH only) never starts it and shows no error. `torlek doctor` says whether it is running,
installed but not running, or not installed, and the command that fixes it. A hand-made unit of
that name that runs `torlek notify` is replaced by the install, which says so. To not have the
service, set `autostart = false` in the owner configuration and run `torlek daemon install`
again, which removes it; `torlek notify` still runs by hand:

```toml
[notify]
autostart = false
```

Run by hand, it runs until you stop it. It needs `notify-send` for notifications and
`canberra-gtk-play`, `pw-play` or `paplay` for sounds; without them it keeps running and logs
which outlet is off. Turn single events off in the owner configuration, then start it again:

```toml
[notify.desktop]
finished = false    # no notification when a session finishes
[notify.sound]
question = false    # no sound for a question
```

Each event has a sound of Torlek's own (a kalimba for `finished`, marimbas for `question` and
`failure`, glass for `hold`, a soft falling sine for `quota`); a low disk plays your sound theme's `dialog-warning`, a
quota alert its `dialog-information` and a completed turn its `message`. To use your own sound for an event, name the file by its absolute path.
`.oga` and `.wav` are safe with every player; others depend on the one installed. A relative
path, an unknown event or a file that is missing or unreadable is refused when the configuration
loads, naming the key and the path:

```toml
[notify.sound.files]
question = "/home/me/sounds/question.wav"
```

`torlek notify test EVENT` plays that event's sound once, with your files and settings, and
exits with an error when it cannot. An agent's own terminal bell (Claude Code `terminal_bell`,
Codex `bel`) is a second sound the notifier does not control.

The events are `failure`, `hold`, `question`, `quota`, `disk`, `usage`, `budget`, `finished` and
`turn`. `budget` is told once when a turn ends past a task's or a session's budget of agent minutes. `disk`
is told when free space falls below the floor, once per fall: not again while it stays low, but
again when it rises above the floor and falls below it again. `usage` is told once per threshold
and window: when the five-hour window passes 80 %, again at 95 %, and again after it resets. `quota`
is a session stopped at its limit; `usage` warns before that, so you can turn it off apart. `finished` means the
session's task item is marked done; a session that exits by itself is a `failure`. A completed turn
alone is the `turn` event, which is off by default for the desktop and the sound; set `turn = true`
under `[notify.desktop]` or `[notify.sound]` to be told of every one.

The notifier writes one line to its standard error for every notice it tells or skips, with the
event, the session, what the desktop and the sound did and why one did not (a setting, a hold, a
missing program). Read them with `journalctl --user -u torlek-notify` when it runs as a service, to
find which event notifies you.

To keep it quiet for a while, `torlek notify away on`; `torlek notify away off` ends it, and so
does logging out where your desktop sets `XDG_RUNTIME_DIR`. Your own programs can hold it quiet as well: a program that exits 0
while you are in a meeting or playing, named in the owner configuration with an absolute path,
which the notifier runs every five seconds:

```toml
[notify.hold]
meeting = "/home/me/bin/in-a-meeting"
```

While a hold stands nothing shows and nothing plays; when the last one ends, one quiet
notification lists what still needs you.

While it runs, `torlek notify` also keeps a status file for your bar: the sessions, what each
needs you for, how many need you now and which holds stand. It sits in the profile's runtime directory
(`paths.runtime_dir` in `torlek config show`), usually `$XDG_RUNTIME_DIR/torlek/status.json`
(`torlek-NAME` for a named profile). Its schema is in the
[cockpit-notify README](../crates/cockpit-notify/README.md#status-file). The notifier rewrites
it every five seconds, so an older `written_at` means it stopped. For example, a waybar
`custom` module can show the count, and nothing once the notifier is gone, with:

```sh
jq -c --argjson now "$(date +%s)" '
  if $now - .written_at > 15 then {text: "", class: "gone"}
  else {text: "\(.needs_you)", class: (if .needs_you > 0 then "needs-you" else "idle" end)} end' \
  "$XDG_RUNTIME_DIR/torlek/status.json"
```

## Updates

Torlek tells you when a newer release is available, and `U` in the TUI or `torlek upgrade VERSION` in a terminal installs it. Nothing is downloaded, installed or restarted until you ask.

- **When it checks.** At most once a day, when you run `torlek doctor` or `torlek session list` in a terminal, or while `torlek tui` is open, with a 3 second limit and the answer cached. Offline, rate-limited or failed checks print nothing and are not retried until the next day. Piped output, scripts and agent sessions never check or print a notice. A notice appears at most once a day.
- **What it offers.** The newest release of your channel or the next one (an alpha installation is offered the next beta; a beta installation is never offered an alpha), never an older one, a draft, or a release without an archive for your platform. A build that is not from a release archive has nothing to compare.
- **Your choices**, kept in `update.json` in the state directory:

  | Command | Effect |
  | --- | --- |
  | `torlek update` | Shows the cached release, its notes and how to update. Changes nothing. |
  | `torlek upgrade` | Says what an upgrade would do and how the last one ended. Changes nothing. |
  | `torlek upgrade VERSION` | Installs the offered release. |
  | `torlek update later` | No reminders for 3 days. |
  | `torlek update skip` | No reminders about the offered version; a newer release is announced again. |
  | `torlek update checks off` / `on` | Turns automatic checks off or on. |
  | `torlek update check` | Asks the release list now, even with checks off. |

- **Upgrading.** `torlek upgrade VERSION` works for an installation unpacked as the README shows, on systemd. It downloads the new release's `install.sh`, checks it against the release's checksums (and its provenance when `gh` is logged in), and unpacks the release beside the installed one. Then it stops the daemon, backs up the state database, switches `torlek` to the new release, installs its daemon and waits for it to answer. Running sessions continue on their old bundle; the daemon is away for a few seconds. It runs as its own user service, so you can close the terminal. Alpha releases may reset your data: read the release notes first.
- **When an upgrade fails.** Up to the daemon's stop, nothing of the installed release has changed; those steps, downloads included, may take 30 minutes together, and `torlek upgrade` names the user service to stop if you do not want to wait. After it, Torlek puts the previous release, its database and its daemon back when the new daemon does not answer within two minutes (`TORLEK_UPGRADE_WAIT_SECONDS=300 torlek upgrade VERSION` gives it five), stops by itself, or does not know the database's schema. `torlek upgrade` names the step that failed and why. If going back failed too, or the upgrade was cut short (a power cut), it prints the commands that bring the previous release back. Run them before you upgrade again; once the installed release's daemon answers, they are no longer shown, because restoring the old database then would lose newer work.
- **Who can upgrade.** You, from the TUI or your own terminal: `torlek upgrade` refuses inside an agent session. That stops an accident. What keeps an agent away from your installation is its sandbox: with `agents.sandbox = "off"` an agent can run `install.sh` itself, like any other program of yours.
- **By hand.** `torlek update` also prints the README's download, checksum and unpack commands for the new version, then `torlek daemon install`, which replaces the running daemon (stop, then start) while agent sessions keep running.
- **In the TUI.** The last row of every screen names the installed release, for example `torlek 0.1.0-alpha.9`. A newer release shows beside it, such as `torlek 0.1.0-alpha.9 -> 0.1.0-alpha.10 available`; press `V` for its release notes and link. `later`, `skip` and `checks off` remove the marker within a few seconds, and nothing is marked offline with nothing cached. The check runs apart from drawing and keys. On a phone-width terminal the row is left out while a session is open full screen. An archive unpacked outside `~/.local/lib/torlek` is not followed to a later one: the row names the release `torlek tui` was run from.
- **Upgrading from the TUI.** Press `U`, on the list or in the `V` view, then `y` to confirm the version; any other key cancels. It runs `torlek upgrade VERSION`, and the last row and `V` show each step, also while the daemon is away. You can close the TUI: the upgrade goes on, and `V` shows it when you come back. At the end press `R` in `V` to reopen the TUI on the new release. If it fails, `V` names the step, the reason, and that the previous release still runs or that `torlek upgrade` prints the commands that bring it back. Behind a proxy that only your shell knows, upgrade from that shell. `U` is offered only where `torlek upgrade` works.
- **When the parts differ.** After an install, the row names the installed release, the running TUI and the running daemon, and counts the sessions on an older bundle. `V` lists those sessions and says how to bring each part up to date: press `R` there to reopen the TUI on the installed release, restart the daemon with `torlek daemon install`, then restart each session (`r` in the list). A TUI from before this row (0.1.0-alpha.9 and earlier) stays open across `torlek tui` until the manager session is closed.
- **After an update.** `torlek version --all` names the release the running daemon runs and each live session's bundle, so "installed, but this daemon and these sessions still run the previous release" reads as a normal, explained state. A daemon of another release than the installed one is told to stop and start; a session keeps its bundle until it is restarted.
- **Old sandbox services.** A profile used with Torlek's earlier Greywall and Greyproxy sandbox may still hold its `torlek-greyproxy-<profile>` service and state. `torlek doctor` lists them. Once no session that an earlier release launched in Greywall still runs, `torlek doctor --remove-old-sandbox` stops the service and deletes them.
- **Not supported yet.** An installation that is not a release archive unpacked in `~/.local/lib/torlek` as the README shows (a distribution package once #562, #563 and #565 publish them, an archive unpacked elsewhere, or a build from source) is told so, with no commands: update it the way you installed it. There is no macOS build (#568). The check needs `curl`, which the install route needs as well.

## Help and support

Start with `torlek doctor`, `torlek version --all` and `torlek init`.
The [CLI guide](../crates/cockpit-cli/README.md) lists current verbs.
`torlek docs` lists the installed agent instruction topics; `torlek docs TOPIC` reads one and `torlek --skill` prints the full agent manual through the daemon.
The [latest published user guide](https://androlax2.github.io/agent-cockpit/latest/) includes generated CLI help and effective configuration defaults, with source and binary provenance.
The generated protocol schema is still planned in [#295](https://github.com/Androlax2/agent-cockpit/issues/295).

For a Torlek problem, create and inspect a local bug-report draft:

```sh
torlek bug-report new 'Describe what happened' --steps 'Describe how to reproduce it'
torlek bug-report list
torlek bug-report show ID
```

Each draft includes a support bundle. Inspect its listed contents before sharing it.
Torlek's diagnostic logs exclude hosted prompts, agent output, shell commands, credentials and environment values; your own description may still contain private details.
`torlek bug-report send ID` opens a prefilled GitHub issue in your browser; you review and submit it, then attach the bundle yourself.
Torlek cannot see that you submitted it, so the draft is listed as opened until you record its issue: in the TUI press `B`, select the draft and press Enter, or run `torlek bug-report send ID --filed ISSUE_URL`. The issue's number works in place of its URL.
Nothing is filed automatically. There is no standalone `torlek support-bundle` CLI verb yet.
If the daemon is unavailable, use [GitHub issues](https://github.com/Androlax2/agent-cockpit/issues) with your version, platform and reproduction steps, excluding secrets.
Report security problems through [Security](../SECURITY.md).

To contribute, read [Contributing](../CONTRIBUTING.md). Architecture proposals and decisions live in the [greenfield design reports](design/greenfield/README.md) and [decision records](decisions/README.md).
