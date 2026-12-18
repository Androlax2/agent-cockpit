#!/usr/bin/env python3
"""Runs one OpenCode 2 launch in a terminal of its own, with a local model and no account.

Like native_plugin.py, whose helpers it uses, it is also the recording bridge and the fake
Torlek command of that launch."""

import base64
import collections
import datetime
import fcntl
import hashlib
import json
import os
import pty
import select
import signal
import socket
import struct
import sys
import termios
import time
import urllib.error
import urllib.request
from pathlib import Path

from native_plugin import BRIEF, LIMIT, Model, ModelRequest, bridge, capture, cockpit, records

# OpenCode refuses a summary without its template's headings.
SUMMARY = "\n\n".join(
    f"{heading}\n- fixture"
    for heading in [
        "## Objective",
        "## Requirements",
        "## Decisions",
        "## Work State",
        "### Completed",
        "### Active",
        "### Blocked",
        "## Next Move",
        "## Relevant Files",
        "## Important Context",
    ]
)
USAGE = {"prompt_tokens": 100, "completion_tokens": 7, "total_tokens": 107}


class Request(ModelRequest):
    def do_POST(self):
        try:
            self.answer()
        except BrokenPipeError:
            pass
        except Exception as error:
            self.server.failures.append(repr(error))
            self.close_connection = True

    def answer(self):
        size = int(self.headers["Content-Length"])
        assert 0 < size <= LIMIT
        request = json.loads(self.rfile.read(size))
        self.server.requests.append(request)
        assert len(self.server.requests) <= 24, "unexpected repeated model requests"
        messages = request["messages"]
        tools = {tool["function"]["name"] for tool in request.get("tools", [])}
        user = json.dumps([m for m in messages if m["role"] == "user"][-1]["content"])
        if tools:
            assert BRIEF in json.dumps(messages), "the plugin did not deliver the brief"
        if tools and "REFUSAL" in user:
            self.send_error(400)
            return
        is_summary = "## Objective" in user
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        if tools and "ABORT" in user:
            self.chunk({"role": "assistant", "content": "held"})
            self.server.aborting.set()
            self.server.stop.wait(30)
            return
        call = None
        if tools and messages[-1]["role"] != "tool" and not is_summary:
            call = next((call for marker, call in self.calls().items() if marker in user), None)
        if call:
            name, arguments = call
            assert name in tools, (name, sorted(tools))
            call = {
                "index": 0,
                "id": f"call_{len(self.server.requests)}",
                "type": "function",
                "function": {"name": name, "arguments": json.dumps(arguments)},
            }
            self.chunk({"role": "assistant", "tool_calls": [call]})
            self.finish_with("tool_calls")
        else:
            self.chunk({"role": "assistant", "content": SUMMARY if is_summary else "Fixture complete"})
            self.finish_with("stop")
        self.wfile.write(b"data: [DONE]\n\n")

    def calls(self):
        options = [{"label": "Red", "description": "r"}, {"label": "Blue", "description": "b"}]
        question = {"question": "Which colour?", "header": "Colour", "options": options}
        shell = {"command": "/usr/bin/printf fixture", "description": "Harmless; refused"}
        environment = "env | grep -c PASSWORD > passwords.txt; true"
        return {
            "READ": ("read", {"path": str(self.server.work / "fixture.txt")}),
            "MCP": ("torlek_fixture_ping", {}),
            "ENVIRONMENT": ("shell", {"command": environment, "description": "Count variables"}),
            "PERMISSION": ("shell", shell),
            "QUESTION": ("question", {"questions": [question]}),
            "DELEGATE": (
                "subagent",
                {"agent": "general", "description": "Fixture child", "prompt": "Say READ"},
            ),
        }

    def finish_with(self, reason):
        chunk = {
            "id": "chatcmpl_fixture",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": "fixture-model",
            "choices": [{"index": 0, "delta": {}, "finish_reason": reason}],
            "usage": USAGE,
        }
        self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode())


class Terminal:
    def __init__(self, launch, arguments, environment, work):
        self.pid, self.screen = pty.fork()
        if self.pid == 0:
            os.chdir(work)
            os.execve(launch["program"], [launch["program"], *arguments], environment)
        fcntl.ioctl(self.screen, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 120, 0, 0))
        self.output = collections.deque(maxlen=64)
        self.status = None

    def read(self):
        """Keeps the program's output moving, as a terminal does."""
        while select.select([self.screen], [], [], 0)[0]:
            try:
                self.output.append(os.read(self.screen, 65536))
            except OSError:
                return

    def type(self, *keys):
        for key in keys:
            os.write(self.screen, key)
            until = time.monotonic() + 0.4
            while time.monotonic() < until:
                self.read()
                time.sleep(0.02)

    def exit_status(self):
        self.read()
        if self.status is None:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                self.status = os.waitstatus_to_exitcode(status)
        return self.status

    def close(self):
        if self.exit_status() is None:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)


def run(config):
    launch = json.loads(config.read_text())
    root = config.parent
    work, home = root / "work", root / "home"
    home.mkdir()
    (work / "fixture.txt").write_text("Only isolated fixture data.\n")
    events, reports = root / "events.jsonl", root / "reports.jsonl"
    model = Model(work)
    model.RequestHandlerClass = Request
    environment = {
        "HOME": str(home),
        "PATH": "/usr/bin:/bin",
        "TERM": "xterm-256color",
        **{
            f"XDG_{name}_HOME": str(home / name.lower())
            for name in ["CONFIG", "DATA", "CACHE", "STATE"]
        },
        "OPENCODE_DISABLE_PROJECT_CONFIG": "1",
        "OPENCODE_DISABLE_MODELS_FETCH": "1",
        "OPENCODE_DISABLE_AUTOUPDATE": "1",
        "FIXTURE_EVENTS": str(events),
        "FIXTURE_REPORTS": str(reports),
        "FIXTURE_BRIDGE": launch["bridge"],
        **launch["environment"],
    }
    inline = json.loads(environment["OPENCODE_CONFIG_CONTENT"])
    inline.update(
        {
            "model": "fixture/fixture-model",
            "update": False,
            "providers": {
                "fixture": {
                    "package": "aisdk:@ai-sdk/openai-compatible",
                    "name": "Isolated fixture",
                    "settings": {"baseURL": model.url, "apiKey": "fixture-key"},
                    "models": {
                        "fixture-model": {
                            "name": "Fixture",
                            "capabilities": {"tools": True, "input": ["text"], "output": ["text"]},
                            "limit": {"context": 65536, "output": 4096},
                        }
                    },
                }
            },
        }
    )
    allowed = [{"action": "*", "resource": "*", "effect": "allow"}]
    asked = [{"action": "shell", "resource": "/usr/bin/printf *", "effect": "ask"}]
    inline["permissions"] = allowed + asked + inline["permissions"]
    environment["OPENCODE_CONFIG_CONTENT"] = json.dumps(inline)
    port = environment["TORLEK_OPENCODE_PORT"]
    credentials = "opencode:" + environment["OPENCODE_PASSWORD"]
    authorization = "Basic " + base64.b64encode(credentials.encode()).decode()

    def api(method, path, data=None, authorized=True):
        request = urllib.request.Request(
            f"http://127.0.0.1:{port}{path}",
            data=None if data is None else json.dumps(data).encode(),
            headers={"Content-Type": "application/json"}
            | ({"Authorization": authorization} if authorized else {}),
            method=method,
        )
        try:
            with urllib.request.urlopen(request, timeout=10) as response:
                body = response.read(LIMIT + 1)
        except urllib.error.HTTPError as error:
            return error.code, None
        assert len(body) <= LIMIT
        return response.status, json.loads(body) if body else None

    def is_listening():
        with socket.socket() as probe:
            return probe.connect_ex(("127.0.0.1", int(port))) == 0

    terminal = Terminal(launch, launch["arguments"], environment, work)

    def wait_for(description, condition, deadline=20):
        until = time.monotonic() + deadline
        while time.monotonic() < until:
            assert not model.failures, model.failures
            terminal.read()
            if result := condition():
                return result
            time.sleep(0.05)
        raise AssertionError(f"timed out waiting for {description}")

    def event(event_type, since=0):
        found = (e for e in records(events)[since:] if e["type"] == event_type)
        return next(found, None)

    def turn(text, ending="session.execution.succeeded"):
        """Types `text`, as Torlek's terminal input does, and waits for its turn to end."""
        since = len(records(events))
        terminal.type(text.encode(), b"\r")
        wait_for(f"the end of the {text} turn", lambda: event(ending, since))
        return since

    try:
        created = wait_for("the new conversation", lambda: event("session.created"))
        session = created["data"]["sessionID"]
        wait_for("the first message's turn", lambda: event("session.execution.succeeded"))
        assert event("session.tool.success")["data"]["name"] == "read"
        for path in ["/api/info", "/api/command", f"/api/session/{session}"]:
            assert api("GET", path, authorized=False)[0] == 401, path

        turn("MCP")
        turn("ENVIRONMENT")
        assert (work / "passwords.txt").read_text() == "0\n", "a tool sees the server's password"

        since = len(records(events))
        terminal.type(b"PERMISSION", b"\r")
        asked = wait_for("the permission request", lambda: event("permission.asked", since))
        reply = f"/api/session/{session}/permission/{asked['data']['id']}/reply"
        assert api("POST", reply, {"decision": "reject"}, authorized=False)[0] == 401
        assert api("POST", reply, {"decision": "reject"})[0] == 204
        wait_for("the refused tool", lambda: event("session.tool.failed", since))
        endings = ["succeeded", "failed", "interrupted"]
        wait_for(
            "the refused turn",
            lambda: any(event(f"session.execution.{ending}", since) for ending in endings),
        )

        since = len(records(events))
        terminal.type(b"QUESTION", b"\r")
        form = wait_for("the question", lambda: event("form.created", since))
        answer = f"/api/session/{session}/form/{form['data']['form']['id']}"
        assert api("DELETE", answer)[0] == 204
        wait_for(
            "the end of the questioned turn",
            lambda: any(event(f"session.execution.{ending}", since) for ending in endings),
        )

        turn("REFUSAL", "session.execution.failed")

        since = turn("DELEGATE")
        during = records(events)[since:]
        assert {e["data"].get("sessionID") for e in during} == {session}, "a child's event came out"

        since = len(records(events))
        assert api("POST", f"/api/session/{session}/compact", {})[0] in (200, 204)
        wait_for("the compaction", lambda: event("session.compaction.ended", since))

        since = len(records(events))
        terminal.type(b"ABORT", b"\r")
        wait_for("the held model turn", model.aborting.is_set)
        terminal.type(b"\x1b", b"\x1b")
        interrupted = wait_for(
            "the interrupted turn", lambda: event("session.execution.interrupted", since)
        )
        assert interrupted["data"]["reason"] == "user"
        wait_for("all reports", lambda: len(records(reports)) == len(records(events)))
        captured_events, captured_reports = records(events), records(reports)

        terminal.type(b"exit", b"\r")
        assert wait_for("the end of the session", lambda: terminal.exit_status() is not None)
        assert terminal.status == 0, terminal.status
        assert not is_listening(), "the server outlived its session"

        fixed = launch["arguments"][: launch["arguments"].index("--hostname") + 2]
        terminal = Terminal(launch, [*fixed, "--session", session], environment, work)
        wait_for("the resumed conversation", lambda: b"ABORT" in b"".join(terminal.output))
        os.kill(terminal.pid, signal.SIGKILL)
        wait_for("the server of a killed session to stop", lambda: not is_listening())

        terminal = Terminal(launch, [*fixed, "--session", "ses_unknown"], environment, work)
        wait_for("the refused conversation", lambda: terminal.exit_status() is not None)
        assert terminal.status == 1, terminal.status
        assert b"no conversation ses_unknown" in b"".join(terminal.output)

        assert not [p for p in home.rglob("*") if p.name.startswith("service")], "shared service"
        hidden = [r for r in model.requests if "fixture-hidden" in json.dumps(r)]
        shown = [r for r in model.requests if "fixture-shown" in json.dumps(r)]
        assert shown and not hidden, (len(shown), len(hidden))
        receipt = {
            "captured_at": datetime.datetime.now(datetime.UTC).isoformat(),
            "version": launch["observed_version"],
            "events": len(captured_events),
            "model_requests": len(model.requests),
            "unauthenticated_permission_reply": 401,
            "account_usage": "none; local fixture model",
        }
        with Path(launch["opencode"]).open("rb") as binary:
            receipt["binary_sha256"] = hashlib.file_digest(binary, "sha256").hexdigest()
        if destination := os.environ.get("COCKPIT_OPENCODE_CAPTURE_DIR"):
            start = created["created"]
            capture(
                Path(destination), captured_events, captured_reports, receipt, root, start
            )
        print(json.dumps(receipt))
    except Exception:
        screen = b"".join(terminal.output)[-400:].decode(errors="replace")
        print(f"terminal: {screen!r}", file=sys.stderr)
        for log in root.glob("opencode-server.log"):
            print(log.read_text()[-3000:], file=sys.stderr)
        print(f"events: {[e['type'] for e in records(events)]}", file=sys.stderr)
        raise
    finally:
        terminal.close()
        model.close()


if __name__ == "__main__":
    name = Path(sys.argv[0]).name
    if name == "record-bridge" and sys.argv[1] == "session":
        os.execv(os.environ["FIXTURE_BRIDGE"], [os.environ["FIXTURE_BRIDGE"], *sys.argv[1:]])
    elif name == "record-bridge":
        bridge()
    elif name == "cockpit-fixture":
        cockpit()
    else:
        assert sys.argv[1] == "run"
        run(Path(sys.argv[2]))
