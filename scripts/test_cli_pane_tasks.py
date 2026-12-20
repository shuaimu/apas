#!/usr/bin/env python3
"""Exercise the actual APAS binaries on loopback with a stand-in provider TUI.

Build with cargo build -p apas -p apas-server first. The fixture needs Linux
for process-owned Codex rollouts. All state, logins and executables live in a
temporary directory. No model service, provider credentials or browser needed.
"""
import argparse
import concurrent.futures
import contextlib
import json
import os
from pathlib import Path
import secrets
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import uuid

# Hold the native transcript open, like the real TUI, so APAS has to prove
# process ownership when more than one Codex terminal runs in this checkout.
PROVIDER = r'''#!/usr/bin/python3
import json, os, pathlib, sys, tty, uuid
tty.setraw(0)
args = sys.argv[1:]
claude = "--session-id" in args
sid = args[args.index("--session-id") + 1] if claude else str(uuid.uuid4())
cwd = os.getcwd()
home = pathlib.Path.home()
folder = (home / ".claude/projects" / cwd.replace("/", "-") if claude
          else home / ".codex/sessions/2026/01/01")
folder.mkdir(parents=True, exist_ok=True)
path = folder / (sid + ".jsonl" if claude else "rollout-" + sid + ".jsonl")
out = path.open("a", buffering=1)

def emit(**data):
    print(json.dumps(data), file=out)

def event(kind):
    if not claude:
        emit(type="event_msg", payload={"type":kind})

def text(role, message, final=False):
    if claude:
        emit(type=role, message={"content":message, "stop_reason":"end_turn" if final else None})
    else:
        phase = "final_answer" if final else "commentary"
        emit(type="response_item", payload={"type":"message", "role":role, "content":[{"text":message}],
                                            "phase":phase if role == "assistant" else None})

if not claude:
    emit(type="session_meta", payload={"id":sid, "cwd":cwd, "thread_source":"user"})
count = 0

def submit(prompt):
    global count
    # Independent evidence of delivery even after the rollout file closes.
    with (home / "submissions.jsonl").open("a") as submissions:
        print(json.dumps(prompt), file=submissions)
    count += 1
    event("task_started")
    text("user", prompt)
    text("assistant", "partial progress")
    if prompt in ("hold", "exit on interrupt"):
        return
    if prompt == "ask":
        emit(type="assistant", message={"stop_reason": "tool_use", "content": [
            {"type":"tool_use", "id":"q", "name":"AskUserQuestion",
             "input":{"questions":[{"question":"Which option?"}]}}]})
        return
    if prompt == "failure":
        event("error")
        return
    if prompt == "no final":
        event("task_complete")
        return
    text("assistant", f"reply {count}: {prompt}", True)
    event("task_complete")

submit(args[-1])
buf = bytearray()
while True:
    data = os.read(0, 4096)
    if not data:
        break
    if data == b"\x1b":
        if args[-1] == "exit on interrupt":
            break
        if claude:
            text("user", "[Request interrupted by user]")
        else:
            event("turn_aborted")
        continue
    buf.extend(data)
    if buf.endswith(b"\r"):
        assert buf.startswith(b"\x1b[200~") and buf.endswith(b"\x1b[201~\r"), repr(buf)
        prompt = buf[6:-7].decode()
        if prompt == "release rollout":
            # The old file still exists but its provider no longer holds it.
            out.close()
            (home / "released").touch()
        else:
            submit(prompt)
            if prompt == "manual prompt":
                (home / "manual").touch()
        buf.clear()
'''

# Use the browser protocol to inspect the tabs and close one. Node 22+
# provides a WebSocket client without installing any test dependencies.
DASHBOARD = r'''
const {url, token, project, target, ids, manual, release} = JSON.parse(require("fs").readFileSync(0));
const ws = new WebSocket(url);
const send = (type, fields) => ws.send(JSON.stringify({type, ...fields}));
const timer = setTimeout(() => {throw Error("Timed out waiting for dashboard roster")}, 10000);
ws.onopen = () => send("authenticate", {token, capabilities: ["project_policy_v1"]});
let closing = false;
ws.onmessage = ({data}) => {
    const msg = JSON.parse(data);
    if (msg.type === "authenticated") send("attach_session", {session_id:project});
    if (msg.type === "error" || msg.type.endsWith("_rejected") || msg.type === "authentication_failed")
        throw Error(JSON.stringify(msg));
    if (msg.type !== "pane_list" || msg.session_id !== project) return;
    const tabs = new Map(msg.panes.map(pane => [pane.cli_task?.task_id, pane]));
    if (!closing) {
        if (!ids.every(id => tabs.get(id)?.kind === "terminal")) throw Error("Missing dashboard tab");
        closing = true;
        for (const [id, text] of [[manual, "manual prompt"], [release, "release rollout"]]) {
            const data_b64 = Buffer.from("\x1b[200~" + text + "\x1b[201~\r").toString("base64");
            send("terminal_input", {session_id:project, pane_id:tabs.get(id).pane_id, data_b64});
        }
        send("remove_pane", {session_id:project, pane_id:tabs.get(target).pane_id});
    } else if (!tabs.has(target)) {
        clearTimeout(timer);
        ws.close();
    }
};
'''


def eventually(check, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.1)
    raise AssertionError("Timed out waiting for " + check.__name__)


@contextlib.contextmanager
def running(command, env, cwd, log):
    with log.open("ab") as output:
        proc = subprocess.Popen(command, cwd=cwd, env=env, stdout=output,
                                stderr=output, stdin=subprocess.DEVNULL)
        try:
            yield proc
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def exercise(root, binaries, hosted, dashboard):
    server, cli = binaries / "apas-server", binaries / "apas"
    project = root / "work"
    config = root / "config"
    runtime = root / "runtime"
    home = root / "home"
    bin_dir = root / "bin"
    for folder in [project, config, runtime, home, bin_dir]:
        folder.mkdir(mode=0o700)
    # Keep standalone runs independent of any real tmux server and HOME.
    if not hosted:
        (bin_dir / "tmux").write_text("#!/bin/sh\nexit 1\n")
        (bin_dir / "tmux").chmod(0o700)
    provider = bin_dir / "provider"
    provider.write_text(PROVIDER)
    provider.chmod(0o700)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    http = f"http://127.0.0.1:{port}"
    server_cfg = root / "server.toml"
    db = root / "data" / "test.db"
    server_cfg.write_text(f"""[server]
host = "127.0.0.1"
port = {port}
[database]
path = "{db}"
[auth]
jwt_secret = "{secrets.token_hex(32)}"
token_expiry_hours = 1
self_signup_email_domains = ["example.test"]
[summaries]
enabled = false
""")
    env = dict(HOME=str(home), PATH=f"{bin_dir}:/usr/bin:/bin",
               APAS_CONFIG=str(server_cfg), APAS_CONFIG_DIR=str(config),
               XDG_RUNTIME_DIR=str(runtime), TMUX_TMPDIR=str(runtime),
               TOKIO_WORKER_THREADS="3", RUST_LOG="info", USER="fixture")
    project_id = str(uuid.uuid4())
    (project / ".apas").write_text(json.dumps(dict(id=project_id, created_at="2026-01-01T00:00:00Z", panes=[])))

    def api(path, body=None):
        data = json.dumps(body).encode() if body else None
        request = urllib.request.Request(http + path, data, {"Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=10) as response:
            return json.load(response)

    def ready():
        try:
            with urllib.request.urlopen(http + "/health", timeout=1):
                return True
        except OSError:
            return False

    def register(name):
        return api("/auth/register", dict(email=f"{name}@example.test", password=secrets.token_urlsafe(24)))["token"]

    def call(*args, code=0, stdin=None, token=None, cwd=project, ci=False, client_env=env):
        command_env = client_env.copy()
        if token:
            command_env["APAS_TOKEN"] = token
        if ci:
            command_env["APAS_CONFIG_DIR"] = str(root / "ci")
            args = (*args, "--server", http)
        result = subprocess.run([cli, *args, "--json"], input=stdin, env=command_env,
                                text=True, capture_output=True, cwd=cwd, timeout=45)
        assert result.returncode == code, (args, result.returncode, result.stdout, result.stderr)
        return json.loads(result.stdout)

    def cli_attached():
        with sqlite3.connect(db) as connection:
            return connection.execute("SELECT 1 FROM sessions WHERE id=?", (project_id,)).fetchone()

    def attachments():
        return (root / "server.log").read_text(errors="replace").count("started local session " + project_id)

    def set_denied(keys):
        metadata = json.loads((project / ".apas").read_text())
        metadata["disallowed_tab_types"] = keys
        (project / ".apas").write_text(json.dumps(metadata))

    with contextlib.ExitStack() as stack:
        def start_server():
            proc = stack.enter_context(running([server], env, root, root / "server.log"))
            eventually(ready)
            return proc
        process = start_server()
        owner, stranger = register("owner"), register("other")
        (config / "config.toml").write_text(f"""[remote]
server = "ws://127.0.0.1:{port}"
token = "{owner}"
[local]
claude_path = "{provider}"
codex_path = "{provider}"
""")
        stack.enter_context(running([cli, "--headless"], env, project, root / "host.log"))
        eventually(cli_attached)
        for args in [("run",), ("status", "invalid-uuid"), ("run", "--provider", "pi", "--prompt", "no")]:
            assert "error" in call(*args, code=2)
        assert "error" in call("run", "--prompt", "refuse", token=stranger, code=1)
        assert "error" in call("run", "--machine", str(uuid.uuid4()), "--prompt", "no such host", code=1)
        assert "error" in call("run", "--prompt", " \n", code=1)
        first = call("run", "--provider", "codex", "--prompt", "hold")
        task = first["task_id"]
        assert first["status"] == "starting" and first["turn"] == 1, first
        assert "error" in call("status", task, token=stranger, code=1)
        assert "error" in call("resume", task, "--prompt", "too soon", code=1)
        assert call("wait", task, "--timeout", "1", code=124)["status"] == "timeout"
        eventually(lambda: call("status", task)["status"] == "running")
        if hosted:
            subprocess.run(["tmux", "-L", "apas-" + project_id, "has-session"],
                           env=env, cwd=project, check=True)
        # An uncertain caller can consult status with its original task UUID.
        # Even a repeated raw POST for that UUID cannot launch another tab.
        replay = urllib.request.Request(http + "/projects/tasks", json.dumps(dict(
            task_id=task, project_id=project_id, provider="codex", prompt="hold")).encode(),
            {"Authorization": "Bearer " + owner, "Content-Type": "application/json"})
        try:
            urllib.request.urlopen(replay, timeout=5)
        except urllib.error.HTTPError as err:
            assert err.code == 409, err
        else:
            raise AssertionError("Duplicate task launch succeeded")
        print("Observed partial output. Authorization, busy and timeout checks passed.", flush=True)
        assert "error" in call("run", "--project", project_id, "--prompt", "no login",
                               ci=True, cwd=root, code=1)
        second = call("run", "--project", project_id, "--prompt", "-", stdin="same\nprompt",
                      ci=True, token=owner, cwd=root)
        other = second["task_id"]
        completed = call("wait", other, "--timeout", "30", "--turn", "1",
                         ci=True, token=owner, cwd=root)
        assert completed["result"] == "reply 1: same\nprompt", completed
        assert not (root / ".apas").exists() and not (root / "ci/daemon.json").exists()
        assert call("status", task)["status"] == "running"
        assert call("stop", task)["status"] == "stopping"
        stopped = call("wait", task, "--timeout", "30", code=1)
        assert stopped["status"] == "stopped" and stopped["result"] is None, stopped
        assert call("stop", task)["status"] == "stopped"
        print("Stopped one of two concurrent Codex tabs without affecting its sibling.", flush=True)
        # Two callers racing for the same completed task can submit only one follow-up.
        def race(_):
            return subprocess.run([cli, "resume", other, "--prompt", "same\nprompt", "--json"],
                                  env=env, text=True, capture_output=True, cwd=root, timeout=20)
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            attempts = list(pool.map(race, range(2)))
        assert sorted(a.returncode for a in attempts) == [0, 1], attempts
        follow = json.loads(next(a.stdout for a in attempts if a.returncode == 0))
        assert follow["task_id"] == other and follow["turn"] == 2 and follow["result"] is None, follow
        assert call("wait", other, "--timeout", "30")["result"] == "reply 2: same\nprompt"
        assert (home / "submissions.jsonl").read_text().splitlines().count(json.dumps("same\nprompt")) == 2
        assert "error" in call("wait", other, "--turn", "1", code=1)
        assert call("resume", task, "--prompt", "continue")["turn"] == 2
        assert call("wait", task, "--timeout", "30")["result"] == "reply 2: continue"
        print("Repeated prompts, concurrent resume and continuation after stop passed.", flush=True)
        claude = call("run", "--provider", "claude", "--prompt", "another provider")
        assert call("wait", claude["task_id"], "--timeout", "30")["result"] == "reply 1: another provider"
        roster = json.loads((project / ".apas").read_text())["panes"]
        assert {p["cli_task"]["task_id"] for p in roster} == {task, other, claude["task_id"]}
        assert all(p["kind"] == "terminal" and p["mode"] == "interactive" for p in roster)
        if dashboard:
            release = call("run", "--prompt", "switch later")["task_id"]
            call("wait", release, "--timeout", "30")
            subprocess.run([shutil.which("node"), "-e", DASHBOARD],
                           input=json.dumps(dict(url=f"ws://127.0.0.1:{port}/ws/web", token=owner,
                                                 project=project_id, target=task, release=release,
                                                 manual=claude["task_id"],
                                                 ids=[task, other, claude["task_id"], release])),
                           env=env, text=True, cwd=root, check=True, timeout=15)
            assert "error" in call("resume", task, "--prompt", "closed", code=1)
            assert call("status", task)["result"] == "reply 2: continue"
            eventually(lambda: (home / "manual").exists() and (home / "released").exists(), seconds=8)
            for stale in [claude["task_id"], release]:
                call("resume", stale, "--prompt", "must never be delivered")
                refused = call("wait", stale, "--timeout", "15", code=1)
                assert refused["status"] == "failed", refused
            transcripts = list(home.rglob("*.jsonl"))
            assert all("must never be delivered" not in path.read_text() for path in transcripts)
            print("Dashboard tabs, manual prompt, lost rollout ownership and closed tab passed.", flush=True)
        failed = call("run", "--prompt", "failure")["task_id"]
        assert call("wait", failed, "--timeout", "30", code=1)["status"] == "failed"
        incomplete = call("run", "--prompt", "no final")["task_id"]
        no_reply = call("wait", incomplete, "--timeout", "30", code=1)
        assert no_reply["status"] == "failed" and no_reply["result"] is None, no_reply
        asked = call("run", "--provider", "claude", "--prompt", "ask")["task_id"]
        question = call("wait", asked, "--timeout", "30", code=3)
        assert question["status"] == "needs_input" and "Which option?" in question["result"]
        assert call("stop", asked)["status"] == "stopping"
        assert call("wait", asked, "--timeout", "30", code=1)["status"] == "stopped"
        early = call("run", "--prompt", "exit on interrupt")["task_id"]
        assert call("stop", early)["status"] == "stopping"
        stopped = call("wait", early, "--timeout", "30", code=1)
        assert stopped["status"] == "stopped", stopped
        print("Failure, pending question and interruption with PTY exit passed.", flush=True)
        set_denied(["terminal:codex"])
        denied = call("run", "--prompt", "disallowed")["task_id"]
        refused = call("wait", denied, "--timeout", "10", code=1)
        assert refused["status"] == "failed" and "allow" in refused["error"], refused
        assert denied not in (project / ".apas").read_text()
        assert "disallowed" not in (home / "submissions.jsonl").read_text()
        set_denied([])
        running_id = call("run", "--prompt", "hold")["task_id"]
        eventually(lambda: call("status", running_id)["status"] == "running")
        prior = attachments()
        process.terminate()
        process.wait(timeout=10)
        start_server()
        assert call("status", other)["result"] == "reply 2: same\nprompt"
        eventually(lambda: attachments() > prior)
        assert call("status", running_id)["status"] == "running"
        assert call("resume", other, "--prompt", "after restart")["turn"] == 3
        assert call("wait", other, "--timeout", "30")["result"] == "reply 3: after restart"
        assert call("stop", running_id)["status"] == "stopping"
        assert call("wait", running_id, "--timeout", "30", code=1)["status"] == "stopped"
        print("Retained results, live control and continuation after server restart passed.", flush=True)

        # Two standalone hosts, two derived machine IDs and one project. A
        # CI caller with just the project UUID has to choose its target.
        remote, second_home, runtime2 = root / "remote", root / "home2", root / "runtime2"
        for folder in (remote, second_home, runtime2):
            folder.mkdir(mode=0o700)
        (remote / ".apas").write_text(json.dumps(dict(id=project_id, created_at="2026-01-01T00:00:00Z", panes=[])))
        second_env = dict(env, USER="second-host", HOME=str(second_home),
                          XDG_RUNTIME_DIR=str(runtime2), TMUX_TMPDIR=str(runtime2))
        prior = attachments()
        stack.enter_context(running([cli, "--headless"], second_env, remote, root / "remote.log"))
        eventually(lambda: attachments() > prior)
        refused = call("run", "--project", project_id, "--prompt", "ambiguous", code=1)
        assert "--machine" in refused["error"], refused
        local = call("run", "--prompt", "second host", client_env=second_env, cwd=remote)
        machine = local["machine_id"]
        assert machine and machine != first["machine_id"]
        assert call("wait", local["task_id"], "--timeout", "30")["result"] == "reply 1: second host"
        routed = call("run", "--project", project_id, "--machine", machine,
                      "--prompt", "targeted", ci=True, token=owner, cwd=root)
        assert call("wait", routed["task_id"], "--timeout", "30")["result"] == "reply 1: targeted"
        assert "targeted" not in (home / "submissions.jsonl").read_text()
        assert "targeted" in (second_home / "submissions.jsonl").read_text()
        print("Two project instances, local selection and explicit remote routing passed.", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=Path(__file__).resolve().parents[1] / "target/debug")
    parser.add_argument("--hosted", action="store_true", help="Allow APAS to use its own tmux socket")
    parser.add_argument("--dashboard", action="store_true", help="Exercise the web socket too (Node 22+)")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="apas-tasks-") as folder:
        root = Path(folder)
        try:
            exercise(root, args.bin_dir.resolve(), args.hosted, args.dashboard)
        except BaseException:
            for log in root.glob("*.log"):
                print(log.name, log.read_text(errors="replace")[-4000:])
            raise
