#!/usr/bin/env python3
"""Exercise named Codex instances on the actual APAS binaries, on loopback.

Build with cargo build -p apas -p apas-server first. A real server and a real
daemon run with temporary accounts, homes and config directories and with a
stand-in for Codex. No model service, browser, provider login or network is
used. It takes about two minutes.

The scenarios are in groups that run side by side. Each group has a server, a
daemon, accounts and namespaces of its own (user, mount, process and network),
so it shares nothing with another, and this needs Linux with unprivileged user
namespaces. For each group:

- it has no network but a loopback, so nothing can reach OpenAI;
- /tmp, /var/tmp, /dev/shm, /var/lib/apas, the runtime directory and the home
  directory are empty stand-ins. What is written there is listed at the end;
- its processes see and can signal only each other, and all of them end with
  it, also when it fails.

At its end each group searches everything its server and its daemon wrote for
the stand-in's codes, tokens and emails and for the instances' names.
"""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
import contextlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import sqlite3
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import urllib.error
import urllib.request
import uuid

CAPABILITY = "codex_instances_v1"
SIGNED_OUT = ("This tab's Codex instance is signed out. Sign in to it, then reboot this tab's "
              "agent.")
MISSING = ("This tab's Codex instance no longer exists on this machine. Close this tab and open "
           "a new one.")
NO_ACCESS = "You cannot use Codex instances on this machine."
NOTICE_CHANGED = "Reload the page to read the current sign-in notice."
HOST = socket.gethostname()
GROUPS = ("first_use", "access_ends", "unfinished_sign_outs", "access_ends_late", "refreshes",
          "logout")

# Answers like `codex app-server` and like Codex's terminal UI. What a test may
# know but no log may contain goes to the control directory, and nowhere else.
CODEX = r'''#!/usr/bin/python3
import json, os, pathlib, secrets, signal, subprocess, sys, threading, time, tty, uuid
control = pathlib.Path("@CONTROL@")
args = sys.argv[1:]
if "--version" in args:
    print("codex-cli 0.179.0")
    sys.exit()
home = pathlib.Path(os.environ.get("CODEX_HOME") or pathlib.Path.home() / ".codex")
auth = home / "auth.json"

def note(event, **data):
    line = json.dumps({"event": event, "pid": os.getpid(), "home": str(home), **data}) + "\n"
    with (control / "events.jsonl").open("a") as events:
        events.write(line)

def secret(kind, value):
    note("secret", kind=kind, value=value)
    return value

def stored_login():
    while True:
        try:
            return json.loads(auth.read_text())
        except FileNotFoundError:
            return None
        except ValueError:
            # Another process is writing it. Codex's app-server then says that
            # nobody is signed in.
            if args == ["app-server"]:
                return None
            time.sleep(0.01)

def whose_login():
    login = stored_login()
    return login and login["tokens"]["account_id"]

def whose_tab():
    """The tab this runs in, as the pane host that started it has it."""
    host = pathlib.Path(f"/proc/{os.getppid()}/cmdline").read_text().split("\0")
    if "--runtime-dir" not in host:
        return {}
    folder = pathlib.Path(host[host.index("--runtime-dir") + 1])
    tab = json.loads((folder / "runtime.json").read_text())
    return {"project": tab["project_id"], "pane": tab["pane_id"], "terminal": tab["instance_id"]}

if args != ["app-server"]:
    # First, because it drops what was typed before.
    tty.setraw(0)
# Something that outlives whoever does not look after it.
child = subprocess.Popen(["sleep", "3600"], stdin=subprocess.DEVNULL,
                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
note("start", args=args, child=child.pid, login=whose_login(), **whose_tab(),
     env={name: os.environ.get(name) for name in
          ("CODEX_HOME", "CODEX_SQLITE_HOME", "CODEX_ACCESS_TOKEN", "CODEX_API_KEY")})


def app_server():
    lock = threading.Lock()

    def send(**message):
        with lock:
            print(json.dumps(message), flush=True)

    def completed(error=None):
        send(method="account/login/completed",
             params={"loginId": "login-1", "success": error is None, "error": error})

    def wait_for_person(code, ended):
        answer = control / ("answer-" + code)
        while not answer.exists():
            if ended.wait(0.05):
                return completed("Login was not completed")
        answer = json.loads(answer.read_text())
        if "refuse" in answer:
            return completed(answer["refuse"])
        store(answer)
        completed()

    def store(person):
        login = {"tokens": {
            "access_token": secret("token", "access-" + secrets.token_hex(12)),
            "refresh_token": secret("token", "refresh-" + secrets.token_hex(12)),
            "account_id": person["account"]}, "email": person["email"]}
        with os.fdopen(os.open(auth, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), "w") as file:
            json.dump(login, file)

    ended = threading.Event()
    for line in sys.stdin:
        request = json.loads(line)
        method = request["method"]
        note("call", method=method)
        if "id" not in request:
            continue
        result = {}
        if method == "account/login/start":
            assert request["params"] == {"type": "chatgptDeviceCode"}, request
            letters = "BCDFGHJKLMNPQRSTVWXZ23456789"
            code = "".join(secrets.choice(letters) for _ in range(9))
            code = secret("code", code[:4] + "-" + code[4:])
            result = {"type": "chatgptDeviceCode", "loginId": "login-1", "userCode": code,
                      "verificationUrl": "https://auth.openai.com/codex/device"}
            threading.Thread(target=wait_for_person, args=(code, ended), daemon=True).start()
        elif method == "account/login/cancel":
            ended.set()
        elif method == "account/read":
            account = login = stored_login()
            if login:
                account = {"type": "chatgpt", "email": login["email"], "planType": "pro"}
            result = {"account": account, "requiresOpenaiAuth": True}
        elif method == "account/logout":
            auth.unlink(missing_ok=True)
        send(id=request["id"], result=result)


def terminal():
    resumed = args[args.index("resume") + 1] if "resume" in args else None
    sid = resumed or str(uuid.uuid4())
    folder = home / "sessions/2026/12/28"
    folder.mkdir(parents=True, exist_ok=True)
    path = folder / ("rollout-" + sid + ".jsonl")
    assert path.exists() == bool(resumed), "a conversation is resumed only in its own home"
    # Held open, as Codex does: this is how APAS finds a tab's conversation.
    rollout = path.open("a", buffering=1)

    def record(kind, **payload):
        print(json.dumps({"type": kind, "payload": payload}), file=rollout)

    def say(role, text):
        record("response_item", type="message", role=role, content=[{"text": text}],
               phase="final_answer" if role == "assistant" else None)

    if not resumed:
        record("session_meta", id=sid, cwd=os.getcwd(), thread_source="user")

    def keep_writing_the_login(login, pause):
        while True:
            auth.write_text(login)
            time.sleep(pause)

    print("stand-in Codex\r", flush=True)
    typed = bytearray()
    while True:
        try:
            data = os.read(0, 4096)
        except OSError:
            data = b""
        if not data:
            # Its terminal is closed.
            if slow:
                time.sleep(3)
                auth.write_text(slow[0])
                note("late")
                child.kill()
            signal.pause() if stubborn else sys.exit()
        typed += data
        if not typed.endswith(b"\r"):
            continue
        prompt = typed.decode().replace("\x1b[200~", "").replace("\x1b[201~", "").strip()
        typed.clear()
        if not prompt:
            continue
        if prompt == "be slow":
            # A Codex that takes three seconds to end when its terminal is
            # closed, and stores a refreshed login on its way out.
            slow.append(auth.read_text())
            for number in (signal.SIGHUP, signal.SIGTERM):
                signal.signal(number, signal.SIG_IGN)
        if prompt == "store it last":
            # One that ends when asked, and stores its login just before.
            def store_and_end(*_, login=auth.read_text()):
                auth.write_text(login)
                note("late")
                os._exit(0)
            for number in (signal.SIGHUP, signal.SIGTERM):
                signal.signal(number, store_and_end)
        if prompt in ("be stubborn", "never end"):
            # A Codex that does not end when asked, and stores its login anew.
            stubborn.append(True)
            for number in (signal.SIGHUP, signal.SIGTERM, signal.SIGINT):
                signal.signal(number, signal.SIG_IGN)
            pause = 0.05 if prompt == "be stubborn" else 1
            threading.Thread(target=keep_writing_the_login, args=(auth.read_text(), pause),
                             daemon=True).start()
        note("prompt", text=prompt, login=whose_login())
        record("event_msg", type="task_started")
        say("user", prompt)
        if prompt == "/logout":
            # Codex removes the login and ends.
            auth.unlink()
            sys.exit()
        if prompt.startswith("refresh"):
            login = stored_login()
            for name in ("access", "refresh"):
                token = secret("token", name + "-" + secrets.token_hex(12))
                login["tokens"][name + "_token"] = token
            if prompt == "refresh as 0.160":
                # It empties the file and writes it in its place. Here it is
                # empty for longer, so that the daemon comes upon that too.
                with auth.open("w") as file:
                    time.sleep(0.3)
                    json.dump(login, file, indent=2)
            else:
                # 0.179 puts another file in its place.
                new = auth.with_name(".auth-" + secrets.token_hex(3))
                with os.fdopen(os.open(new, os.O_WRONLY | os.O_CREAT, 0o600), "w") as file:
                    json.dump(login, file, indent=2)
                new.rename(auth)
            note("refreshed")
        say("assistant", "Answer to: " + prompt)
        record("event_msg", type="task_complete")


stubborn, slow = [], []
if args == ["app-server"]:
    app_server()
else:
    terminal()
'''


def eventually(check, what, seconds=60):
    """The first true answer of `check`, which is asked again and again."""
    deadline = time.monotonic() + seconds
    while True:
        answer = check()
        if answer:
            return answer
        if time.monotonic() > deadline:
            raise AssertionError("Timed out waiting for " + what)
        time.sleep(0.05)


def runs(pid):
    """Whether a process exists and has not merely not been reaped."""
    try:
        text = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return False
    return text.rpartition(")")[2].split()[0] != "Z"


class Socket:
    """Just enough of a WebSocket client. It keeps every message it is sent."""

    def __init__(self, port, path):
        self.stream = socket.create_connection(("127.0.0.1", port), timeout=20)
        key = base64.b64encode(os.urandom(16)).decode()
        self.stream.sendall((f"GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n"
                             "Upgrade: websocket\r\nConnection: Upgrade\r\n"
                             f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
                             ).encode())
        self.input = self.stream.makefile("rb")
        assert b" 101 " in self.input.readline(), "The WebSocket was refused"
        while self.input.readline() != b"\r\n":
            pass
        self.stream.settimeout(None)
        self.messages = []
        self.sending = threading.Lock()
        self.closed = threading.Event()
        threading.Thread(target=self.receive, daemon=True).start()

    def frame(self, opcode, data):
        size = len(data)
        head = bytes([0x80 | opcode])
        if size < 126:
            head += bytes([0x80 | size])
        elif size < 1 << 16:
            head += bytes([0x80 | 126]) + struct.pack(">H", size)
        else:
            head += bytes([0x80 | 127]) + struct.pack(">Q", size)
        mask = os.urandom(4)
        body = bytes(byte ^ mask[index % 4] for index, byte in enumerate(data))
        with self.sending:
            self.stream.sendall(head + mask + body)

    def receive(self):
        text = b""
        with contextlib.suppress(OSError, ValueError):
            while head := self.input.read(2):
                size = head[1] & 0x7F
                if size > 125:
                    size = int.from_bytes(self.input.read(2 if size == 126 else 8), "big")
                data = self.input.read(size)
                opcode = head[0] & 0x0F
                if opcode == 8:
                    break
                if opcode == 9:
                    self.frame(10, data)
                elif opcode in (0, 1):
                    text += data
                    if head[0] & 0x80:
                        self.messages.append(json.loads(text))
                        text = b""
        self.closed.set()

    def send(self, type, **fields):
        self.frame(1, json.dumps({"type": type, **fields}).encode())

    def close(self):
        with contextlib.suppress(OSError):
            self.stream.shutdown(socket.SHUT_RDWR)
        self.stream.close()

    def last(self, type, **fields):
        return next((message for message in reversed(self.messages) if message["type"] == type
                     and all(message.get(key) == value for key, value in fields.items())), None)

    def wait(self, type, seconds=60, **fields):
        return eventually(lambda: self.last(type, **fields), f"{type} {fields}", seconds)


class Viewer(Socket):
    """One page of one person."""

    def __init__(self, test, person, codex=True):
        super().__init__(test.port, "/ws/web")
        self.test, self.person = test, person
        self.codex = codex
        person.viewers.append(self)
        capabilities = ["project_policy_v1", "project_instances_v1", "project_open_state_v1"]
        self.send("authenticate", token=person.token,
                  capabilities=capabilities + [CAPABILITY] * codex)
        answer = self.wait("authenticated")
        assert (CAPABILITY in answer["negotiated_capabilities"]) == codex, answer

    def attach(self, project):
        self.send("attach_session", session_id=project)
        self.wait("session_attached", session_id=project)

    def view(self, machine=None):
        frame = self.last("codex_instances", machine_id=machine or self.test.machine)
        return frame and frame["view"]

    def instance(self, instance):
        """The instance as this person is shown it now."""
        view = self.view() or {"instances": []}
        return next((one for one in view["instances"] if one["instance_id"] == instance), None)

    def shows(self, instance, what, check, seconds=60):
        return eventually(lambda: (one := self.instance(instance)) and check(one) and one,
                          f"{self.person.name} to see {what}", seconds)

    def ask(self, action, instance=None, session=None, machine=None, **fields):
        """One change, and its one answer."""
        request = str(uuid.uuid4())
        if instance:
            fields["instance_id"] = instance
        self.send("change_codex_instance", machine_id=machine or self.test.machine,
                  session_id=session, request_id=request, action={"type": action, **fields})
        self.test.requests.append((self, request))
        return self.wait("codex_instance_receipt", 30, request_id=request)

    def change(self, action, instance=None, **fields):
        receipt = self.ask(action, instance, **fields)
        assert receipt["accepted"], receipt
        return receipt["instance_id"]

    def refused(self, action, instance=None, **fields):
        receipt = self.ask(action, instance, **fields)
        assert not receipt["accepted"], receipt
        return receipt["reason"]

    def sign_in(self, instance, session=None):
        """Start a sign-in. Its code, as this person's page shows it."""
        before = {event["value"] for event in self.test.events("secret")}
        self.change("sign_in", instance, session=session, notice=1)
        shown = self.shows(instance, "a code", lambda one: (
            code := one.get("signing_in", {}).get("code")) and code["user_code"] not in before)
        code = shown["signing_in"]["code"]
        assert shown["signing_in"]["mine"]
        assert code["verification_url"] == "https://auth.openai.com/codex/device"
        assert re.fullmatch(r"[A-Z0-9]{4}-[A-Z0-9]{5}", code["user_code"])
        return code["user_code"]

    def sign_in_and_finish(self, instance, session=None):
        self.person.enter(self.sign_in(instance, session))
        return self.shows(instance, "the login", lambda one: one["state"] == "signed_in")

    def add_tab(self, project, instance=None, machine=None):
        request = str(uuid.uuid4())
        self.send("add_pane", session_id=project, provider="codex", mode="interactive",
                  kind="terminal", machine_id=machine or self.test.machine, request_id=request,
                  **({"codex_instance": instance} if instance else {}))
        return eventually(lambda: next(
            (message for message in self.messages if message["type"] == "add_pane_result"
             and message["request_id"] == request and message["status"] != "starting"), None),
            "an answer about a new tab")

    def terminal_of(self, project, pane):
        """What the server says of a tab's terminal now."""
        count = len(self.messages)
        self.send("terminal_attach", session_id=project, pane_id=pane)
        return eventually(lambda: next(
            (message for message in self.messages[count:] if message["type"] == "terminal_snapshot"
             and message["pane_id"] == pane), None), "a terminal snapshot")

    def terminal(self, tab):
        return self.terminal_of(tab.project, tab.pane)

    def close_tab(self, project, pane):
        self.send("remove_pane", session_id=project, pane_id=pane)
        eventually(lambda: pane not in [one["pane_id"] for one in self.wait(
            "pane_list", session_id=project)["panes"]], "a tab to close")

    def history(self, tab):
        count = len(self.messages)
        self.send("get_session_messages", session_id=tab.project, pane_id=tab.pane, limit=200)
        answer = eventually(lambda: next(
            (message for message in self.messages[count:] if message["type"] == "session_messages"),
            None), "a tab's history")
        return json.dumps(answer["messages"])

    def reboot_refusal(self, tab):
        count = len(self.messages)
        self.send("reboot_pane", session_id=tab.project, pane_id=tab.pane)
        return eventually(lambda: next(
            (message["message"] for message in self.messages[count:]
             if message["type"] == "error"), None), "a refused reboot")


class Person:
    """An APAS account, and a ChatGPT account of the same person."""

    def __init__(self, test, name):
        self.test, self.name = test, name
        self.email = f"{name}-{secrets.token_hex(4)}@example.test"
        self.chatgpt = f"chat-{secrets.token_hex(6)}@mail.test"
        self.account = "account-" + name
        self.password = secrets.token_urlsafe(24)
        self.viewers = []
        account = test.api("/auth/register", {"email": self.email, "password": self.password})
        self.id, self.token = account["user_id"], account["token"]

    def enter(self, code, **answer):
        """What the person does on OpenAI's page."""
        if not answer:
            answer = {"account": self.account, "email": self.chatgpt}
            self.test.logins.append(self)
        path = self.test.control / ("answer-" + code)
        path.with_suffix(".new").write_text(json.dumps(answer))
        path.with_suffix(".new").rename(path)


class Tab:
    def __init__(self, test, viewer, project, instance=None):
        self.test, self.project, self.instance = test, project, instance
        result = viewer.add_tab(project, instance)
        assert result["status"] == "routed", result
        self.pane, self.process = result["pane_id"], None
        self.started(viewer)

    def started(self, viewer):
        """Wait for this tab's next Codex, until its terminal is reported running."""
        before = self.process

        def running():
            last = [event for event in self.test.events("start")
                    if (event.get("project"), event.get("pane")) == (self.project, self.pane)][-1:]
            if not last or last[0] == before:
                return None
            shown = viewer.terminal(self)
            return (shown["lifecycle"] == "running"
                    and shown["instance_id"] == last[0]["terminal"] and last[0])
        self.process = eventually(running, "a tab's Codex")
        assert self.process["home"] == str(self.test.home_of(self.instance)), self.process

    def known(self):
        """This tab, once the daemon has found its conversation. A tab that ends
        before that cannot be resumed."""
        listed = self.test.folders[self.project] / ".apas"
        found = self.test.home_of(self.instance) / "sessions/2026/12/28"

        def recorded():
            pane = next(one for one in json.loads(listed.read_text())["panes"]
                        if one["pane_id"] == self.pane)
            return (found / f"rollout-{pane['session_id']}.jsonl").exists()
        eventually(recorded, "a tab's conversation to be found")
        return self

    def reboot(self, viewer):
        viewer.send("reboot_pane", session_id=self.project, pane_id=self.pane)
        self.started(viewer)

    def type(self, viewer, text):
        count = len(self.test.events("prompt"))
        viewer.send("terminal_conversation_input", session_id=self.project, pane_id=self.pane,
                    text=text, client_msg_id=str(uuid.uuid4()))

        def arrived():
            runs = self.runs()
            if any(event["text"] == text and event["pid"] == self.process["pid"]
                   for event in self.test.events("prompt")[count:]):
                return True
            assert runs, "a tab ended before a prompt arrived"
        eventually(arrived, "a prompt to arrive")

    def runs(self):
        return runs(self.process["pid"])

    def ended(self, viewer, status):
        """Exited with `status`, and its history is still there."""
        shown = eventually(lambda: (now := viewer.terminal(self))["lifecycle"] == "exited" and now,
                           "the tab to be reported as exited")
        assert shown.get("status") == status, shown
        assert not self.runs()


class Test:
    def __init__(self, root, trace):
        self.root = root
        self.trace = trace
        self.data, self.control = root / "data", root / "control"
        self.config, self.runtime, self.home = root / "config", root / "runtime", root / "home"
        for folder in (self.data, self.control, self.config, self.runtime, self.home,
                       self.home / ".codex"):
            folder.mkdir(mode=0o700, exist_ok=True)
        (self.control / "events.jsonl").touch()
        self.codex = root / "bin/codex"
        self.codex.write_text(CODEX.replace("@CONTROL@", str(self.control)))
        self.codex.chmod(0o700)
        # The machine owner's own login, and a token in the daemon's environment
        # that would replace the login of any tab that is given it.
        self.default_token = "default-" + secrets.token_hex(12)
        self.override = "override-" + secrets.token_hex(12)
        (self.home / ".codex/auth.json").write_text(json.dumps({"tokens": {
            "access_token": self.default_token, "refresh_token": self.default_token,
            "account_id": "account-default"}, "email": "default@mail.test"}))
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            self.port = sock.getsockname()[1]
        self.admin_password = secrets.token_urlsafe(24)
        (root / "server.toml").write_text(f"""[server]
host = "127.0.0.1"
port = {self.port}
[database]
path = "{self.data}/apas.db"
[auth]
jwt_secret = "{secrets.token_hex(32)}"
token_expiry_hours = 1
self_signup_email_domains = ["example.test"]
[system_admin]
username = "admin"
bootstrap_password = "{self.admin_password}"
[summaries]
enabled = false
""")
        self.env = dict(HOME=str(self.home), PATH=f"{root}/bin:/usr/bin:/bin", USER="fixture",
                        SHELL="/bin/sh", TOKIO_WORKER_THREADS="4", TERM="xterm-256color",
                        NO_COLOR="1", APAS_CONFIG=str(root / "server.toml"),
                        APAS_CONFIG_DIR=str(self.config),
                        XDG_RUNTIME_DIR=str(self.runtime), TMUX_TMPDIR=str(self.runtime))
        self.server = self.daemon = self.machine = None
        self.names, self.requests, self.logins, self.folders = [], [], [], {}
        self.started = time.monotonic()

    def say(self, text):
        print(f"[{time.monotonic() - self.started:5.0f}s] {text}", flush=True)

    # ---- Processes ------------------------------------------------------

    def start(self, command, log, cwd, **env):
        with (self.root / log).open("ab") as output:
            return subprocess.Popen(command, cwd=cwd, env=dict(self.env, **env), stdout=output,
                                    stderr=output, stdin=subprocess.DEVNULL)

    @property
    def log_level(self):
        return {} if self.trace == "default" else {"RUST_LOG": self.trace}

    def start_server(self, log):
        self.server_log = log
        self.server = self.start([self.root / "bin/apas-server"], log, self.root, **self.log_level)

        def healthy():
            assert self.server.poll() is None, "The server ended"
            with contextlib.suppress(OSError):
                return urllib.request.urlopen(f"http://127.0.0.1:{self.port}/health", timeout=2)
        eventually(healthy, "the server")

    def start_daemon(self, log="daemon-2.log", **env):
        self.daemon = self.start([self.root / "bin/apas", "daemon"], log, self.home,
                                 **{"CODEX_ACCESS_TOKEN": self.override, **self.log_level, **env})

    @staticmethod
    def end(process, number=signal.SIGTERM):
        process.send_signal(number)
        process.wait(timeout=60)

    def crash_daemon(self):
        self.end(self.daemon, signal.SIGKILL)
        eventually(lambda: not self.owner_page.view()["online"], "the machine offline")
        # The input of its private Codex closed with it, which ends that program
        # itself. Nobody was left to end what it had started.
        for event in self.events("start"):
            if event["args"] == ["app-server"]:
                eventually(lambda: not runs(event["pid"]), "a private Codex to end")
                if runs(event["child"]):
                    os.kill(event["child"], signal.SIGKILL)

    def replace_daemon(self):
        connected = self.log(self.server_log).count("Daemon connected")
        self.owner_page.send("reboot_daemon", machine_id=self.machine)
        eventually(lambda: self.log(self.server_log).count("Daemon connected") > connected,
                   "the replaced daemon", 90)
        assert self.daemon.poll() is None, "the daemon replaces itself and keeps its process"

    # ---- What was recorded ----------------------------------------------

    def events(self, kind):
        lines = (self.control / "events.jsonl").read_text().splitlines()
        return [event for event in map(json.loads, lines) if event["event"] == kind]

    def home_of(self, instance):
        return self.store / instance / "home" if instance else self.home / ".codex"

    @property
    def store(self):
        return self.config / "codex"

    def record(self, instance, **changes):
        """An instance in the daemon's list, changed first if no daemon runs."""
        path = self.store / "instances.json"
        listed = json.loads(path.read_text())
        record = next(one for one in listed["instances"] if one["id"] == instance)
        if changes:
            record.update(changes)
            path.write_text(json.dumps(listed))
        return record

    def log(self, name):
        path = self.root / name
        return path.read_text(errors="replace") if path.exists() else ""

    def left_behind(self, home=None):
        """Processes of the stand-in that still run, all or those of one home."""
        return [pid for event in self.events("start") if home in (None, event["home"])
                for pid in (event["pid"], event["child"]) if runs(pid)]

    def audit(self, action=None):
        with contextlib.closing(sqlite3.connect(self.data / "apas.db", timeout=20)) as database:
            rows = database.execute(
                "SELECT action, actor_user_id, target_type, target_id, details "
                "FROM admin_audit_events WHERE action LIKE 'codex_instance%' ORDER BY id")
            return [dict(action=row[0], actor=row[1], target=row[2:4], **json.loads(row[4]))
                    for row in rows if action in (None, row[0])]

    # ---- The server's HTTP interface -------------------------------------

    def api(self, path, body=None, token=None, method=None):
        headers = {"Content-Type": "application/json"}
        if token:
            headers["Authorization"] = "Bearer " + token
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(f"http://127.0.0.1:{self.port}{path}", data, headers,
                                         method=method)
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return json.load(response)
        except urllib.error.HTTPError as error:
            raise AssertionError(f"{method} {path}: {error.code} {error.read()[:500]}") from None

    def register_project(self, name):
        folder = self.root / name
        folder.mkdir()
        result = subprocess.run([self.root / "bin/apas", "register", folder, "--new"], cwd=folder,
                                env=self.env, text=True, capture_output=True, timeout=60)
        assert result.returncode == 0, result
        project = json.loads((folder / ".apas").read_text())["id"]
        self.folders[project] = folder
        return project

    def share_project(self, person, project=None):
        self.api(f"/cluster/projects/{project or self.project}/members", {"user_id": person.id},
                 self.owner.token)

    def unshare_project(self, person, project=None):
        self.api(f"/cluster/projects/{project or self.project}/members/{person.id}",
                 token=self.owner.token, method="DELETE")

    def add_member(self, person):
        self.api("/cluster/members", {"email": person.email,
                                      "allowed_machine_ids": [self.machine]}, self.owner.token)

    def remove_member(self, person):
        self.api(f"/cluster/members/{person.id}", token=self.owner.token, method="DELETE")

    def set_status(self, person, status):
        admin = self.api("/admin/auth/login",
                         {"username": "admin", "password": self.admin_password})["token"]
        self.api(f"/admin/users/{person.id}", {"account_status": status}, admin, "PATCH")

    def add_instance(self, viewer, label):
        """A new instance with a name that nothing else contains."""
        name = f"{label} {secrets.token_hex(5)}"
        self.names.append(name.strip())
        instance = viewer.change("add", name=name)
        shown = viewer.shows(instance, "the new instance", lambda one: True)
        assert shown["name"] == name.strip() and shown["state"] == "signed_out", shown
        return instance

    # ---- Groups of scenarios ------------------------------------------------

    def run(self, group):
        """One group. The scenarios in it build on each other."""
        level = self.trace
        if group == "first_use":
            self.trace = "default"
        self.start_server("server-1.log")
        with ThreadPoolExecutor() as pool:
            self.owner, self.member, self.friend, self.stranger = pool.map(
                lambda name: Person(self, name), ("owner", "member", "friend", "stranger"))
        (self.config / "config.toml").write_text(f"""[remote]
server = "ws://127.0.0.1:{self.port}"
token = "{self.owner.token}"
[local]
claude_path = "/nonexistent"
codex_path = "{self.codex}"
""")
        page = self.owner_page = Viewer(self, self.owner)
        self.start_daemon("daemon-1.log",
                          **({"RUST_LOG": "debug"} if group == "first_use" else {}))
        eventually(lambda: page.last("codex_instances"), "the machine's first report")
        self.machine = page.last("codex_instances")["machine_id"]
        eventually(lambda: page.view()["online"], "the machine online")
        lost_access = getattr(self, group)(level)
        self.audit_history(lost_access or [])
        self.end_everything()
        self.what_people_were_sent()
        self.search("with logging at " + self.trace)

    def first_use(self, level):
        self.an_empty_list_and_names()
        self.projects_and_people()
        self.who_may_do_what()
        self.one_time_codes()
        self.sign_in_at_once()
        self.tabs_on_an_instance()
        self.sign_out_while_tabs_run()
        self.delete_while_a_tab_runs()
        self.search("with default logging")
        # From here on both write all they can into their logs, as they do from
        # the start in the other groups.
        self.trace = level
        self.server_restart()
        self.requested_daemon_restart()
        self.daemon_crash()

    def access_ends(self, _):
        self.a = self.add_instance(self.owner_page, "Kestrel")
        self.c = self.add_instance(self.owner_page, "Plover")
        self.projects_and_people()
        self.friend_page.sign_in_and_finish(self.a, self.project)
        self.tab = Tab(self, self.friend_page, self.project, self.a).known()
        self.other_tab = Tab(self, self.owner_page, self.second, self.a).known()
        self.default_tab = Tab(self, self.owner_page, self.project).known()
        self.share_revoked()
        self.membership_removed()
        self.account_suspended()
        self.pane_host_of_an_earlier_login()
        self.daemon_started_in_a_tab()
        return [self.friend, self.member]

    def unfinished_sign_outs(self, _):
        self.a = self.add_instance(self.owner_page, "Kestrel")
        self.projects_and_people()
        self.member_page.sign_in_and_finish(self.a)
        self.tab = Tab(self, self.owner_page, self.project, self.a).known()
        self.daemon_ends_during_a_sign_out()
        self.codex_outlives_its_daemon()

    def access_ends_late(self, _):
        self.a = self.add_instance(self.owner_page, "Kestrel")
        self.projects_and_people()
        self.access_lost_while_the_machine_is_away()
        self.login_gone_before_access_ends()
        self.older_versions()
        self.sign_in_nobody_asked_for()
        return [self.member]

    def refreshes(self, _):
        self.a = self.add_instance(self.owner_page, "Kestrel")
        self.projects_and_people()
        self.tokens_refreshed_in_tabs()

    def logout(self, _):
        self.a = self.add_instance(self.owner_page, "Kestrel")
        self.projects_and_people()
        self.logout_in_a_tab()

    # ---- Scenarios --------------------------------------------------------

    def an_empty_list_and_names(self):
        page = self.owner_page
        view = page.view()
        assert view["supported"] and view["is_owner"] and view["can_add"], view
        assert view["instances"] == [] and "unavailable_reason" not in view, view
        assert view["owner_email"] == self.owner.email
        # Not a list of no instances with a directory for them: nothing exists.
        assert not self.store.exists()
        for name in ("", "   ", "x" * 41, "default", " DeFault ", "two\nlines"):
            assert page.refused("add", name=name)
        self.a = self.add_instance(page, "  Kestrel ")
        first = self.names[-1]
        assert "already has a Codex login with that name" in page.refused("add", name=first.upper())
        self.b = self.add_instance(page, "Heron é")
        self.names.append("Bittern " + secrets.token_hex(5))
        page.change("rename", self.b, name=self.names[-1])
        page.shows(self.b, "the new name", lambda one: one["name"] == self.names[-1])
        assert page.refused("rename", self.b, name=first)
        for instance in (self.a, self.b):
            assert re.fullmatch("[0-9a-f]{12}", instance)
            config = tomllib.loads((self.store / instance / "home/config.toml").read_text())
            assert config == {"cli_auth_credentials_store": "file",
                              "features": {"daemon_auto_start": False}}, config
            for folder in ("", "home", "sqlite"):
                assert stat.S_IMODE((self.store / instance / folder).stat().st_mode) == 0o700
        assert stat.S_IMODE(self.store.stat().st_mode) == 0o700
        assert stat.S_IMODE((self.store / "instances.json").stat().st_mode) == 0o600
        self.say("a first report without instances; add, rename and the rules for names")

    def projects_and_people(self):
        """Two running projects, a member of the machine, and one of a project."""
        self.project, self.second = self.register_project("work"), self.register_project("other")
        page = self.owner_page

        def listed():
            page.send("list_machines")
            time.sleep(0.5)
            return all(project in json.dumps(page.last("machines") or {})
                       for project in (self.project, self.second))
        eventually(listed, "the registered projects")
        for project in (self.project, self.second):
            page.send("start_machine_project_cli", machine_id=self.machine, project_id=project,
                      all_instances=True)
            eventually(lambda: "started local session " + project in self.log(self.server_log),
                       "a project to run")
            page.attach(project)
        self.member_page, self.stranger_page = (Viewer(self, self.member),
                                                Viewer(self, self.stranger))
        self.friend_page = Viewer(self, self.friend)
        self.older_page = Viewer(self, self.owner, codex=False)
        self.older_page.attach(self.project)
        assert not any(viewer.view() for viewer in
                       (self.member_page, self.friend_page, self.stranger_page))
        # A share of the machine is seen at once, a share of a project where
        # that project is opened.
        self.add_member(self.member)
        self.share_project(self.friend)
        self.friend_page.attach(self.project)
        for viewer in (self.member_page, self.friend_page):
            view = eventually(viewer.view, "a view for " + viewer.person.name)
            assert view["accessible"], view

    def who_may_do_what(self):
        for viewer in (self.member_page, self.friend_page):
            view = viewer.view()
            assert view["accessible"] and not view["is_owner"] and not view["can_add"], view
            assert view["owner_email"] == self.owner.email and len(view["instances"]) == 2
            assert not any(one["can_rename"] or one["can_delete"] or one["can_sign_out"]
                           for one in view["instances"])
            assert all(one["can_sign_in"] for one in view["instances"])
        in_project = {"session": self.project}
        for viewer, where in ((self.member_page, {}), (self.friend_page, in_project)):
            assert "owner" in viewer.refused("add", name="Not allowed", **where)
            assert "owner" in viewer.refused("rename", self.a, name="Not allowed", **where)
            assert "owner" in viewer.refused("delete", self.a, **where)
        # Without the project, a project's member has nothing to do with the
        # machine. A machine that does not exist gets the same answer.
        assert self.friend_page.refused("sign_in", self.a, notice=1) == NO_ACCESS
        for where in ({}, in_project, {"machine": str(uuid.uuid4())}):
            for action, fields in (("add", {"name": "No"}), ("rename", {"name": "No"}),
                                   ("delete", {}), ("sign_in", {"notice": 1}),
                                   ("cancel_sign_in", {}), ("sign_out", {})):
                instance = None if action == "add" else self.a
                assert self.stranger_page.refused(action, instance, **fields, **where) == NO_ACCESS
        self.say("who is shown the machine, and who may add, rename and delete")

    def one_time_codes(self):
        owner, member, friend = self.owner_page, self.member_page, self.friend_page
        phone = Viewer(self, self.member)
        assert member.refused("sign_in", self.a, notice=0) == NOTICE_CHANGED
        code = member.sign_in(self.a)
        phone.shows(self.a, "the code", lambda one: one["signing_in"]["code"]["user_code"] == code)
        for viewer in (owner, friend):
            shown = viewer.shows(self.a, "a sign-in", lambda one: one.get("signing_in"))
            assert shown["signing_in"] == {"mine": False}, shown
            assert not shown["can_sign_in"] and shown["can_cancel"] == (viewer is owner)
            assert "already under way" in viewer.refused("sign_in", self.a, notice=1,
                                                         session=self.project)
        assert "Only the person" in friend.refused("cancel_sign_in", self.a, session=self.project)
        # The phone's browser drops its connection on the way to OpenAI's page.
        phone.close()
        phone = Viewer(self, self.member)
        phone.shows(self.a, "the code again",
                    lambda one: one["signing_in"]["code"]["user_code"] == code)
        self.member.enter(code)
        for viewer in (member, phone, owner, friend):
            shown = viewer.shows(self.a, "the member's login", lambda one: one.get("account"))
            assert shown["account"] == {"email": self.member.chatgpt, "plan": "pro"}, shown
            assert shown["state"] == "signed_in" and "signing_in" not in shown
            assert shown["signed_in_by_email"] == self.member.email
            assert shown["signed_in_by_me"] == (viewer.person is self.member)
            assert shown["can_sign_out"] == (viewer is not friend)
        phone.close()
        assert (self.home_of(self.a) / "auth.json").exists()
        self.say("a sign-in: the code only for its person, on two pages and after a reconnect")

        # Turned down by OpenAI, in words that quote the code.
        code = friend.sign_in(self.b, self.project)
        self.friend.enter(code, refuse=f"code {code} was turned down")
        shown = friend.shows(self.b, "why", lambda one: one.get("failure"))
        assert shown["failure"] == "Codex could not sign in: code [code] was turned down", shown
        owner.shows(self.b, "no sign-in", lambda one: "signing_in" not in one)
        assert "failure" not in owner.instance(self.b)
        # Cancelled by its person, then by the machine's owner.
        for viewer in (friend, owner):
            friend.sign_in(self.b, self.project)
            viewer.change("cancel_sign_in", self.b, session=self.project)
            shown = friend.shows(self.b, "no sign-in", lambda one: one["can_sign_in"])
            assert "failure" not in shown and shown["state"] == "signed_out", shown
        assert not (self.home_of(self.b) / "auth.json").exists()
        eventually(lambda: not self.left_behind(), "the private Codex processes to end")
        self.say("a sign-in that OpenAI refuses, and two that are cancelled")

    def sign_in_at_once(self):
        """Nobody has to wait after an add or a cancel."""
        page = self.owner_page
        self.names.append("Dunlin " + secrets.token_hex(5))
        instance = self.deleted = page.change("add", name=self.names[-1])
        page.sign_in(instance)
        page.change("cancel_sign_in", instance)
        page.sign_in_and_finish(instance)
        page.change("delete", instance)
        eventually(lambda: not page.instance(instance), "the instance to go")
        self.say("a sign-in straight after an add, and straight after a cancelled one")

    def tabs_on_an_instance(self):
        owner, friend = self.owner_page, self.friend_page
        refused = owner.add_tab(self.project, self.b)
        assert refused["status"] == "failed" and "signed out" in refused["error"], refused
        refused = owner.add_tab(self.project, "0123456789ab")
        assert refused["status"] == "failed" and "no longer exists" in refused["error"], refused
        # The friend uses the member's login, and never signed in to it.
        self.tab = Tab(self, friend, self.project, self.a).known()
        self.default_tab = Tab(self, owner, self.project).known()
        self.other_tab = Tab(self, owner, self.second, self.a).known()
        for tab in (self.tab, self.other_tab):
            assert tab.process["login"] == self.member.account
            home = self.home_of(self.a)
            assert tab.process["env"] == {
                "CODEX_HOME": str(home), "CODEX_SQLITE_HOME": str(home.parent / "sqlite"),
                "CODEX_ACCESS_TOKEN": "", "CODEX_API_KEY": ""}, tab.process
        env = self.default_tab.process["env"]
        assert self.default_tab.process["login"] == "account-default"
        assert env["CODEX_HOME"] is None and env["CODEX_ACCESS_TOKEN"] == self.override, env
        owner.shows(self.a, "two running tabs", lambda one: one["running_tabs"] == 2)
        # In one directory, each conversation is found in its own home.
        self.tab.type(friend, "question for the instance")
        self.default_tab.type(owner, "question for the default login")
        eventually(lambda: "Answer to: question for the instance" in owner.history(self.tab),
                   "the instance's conversation")
        eventually(lambda: "Answer to: question for the default login"
                   in owner.history(self.default_tab), "the Default conversation")
        assert "default login" not in owner.history(self.tab)
        assert "the instance" not in owner.history(self.default_tab)
        panes = {pane["pane_id"]: pane for pane in owner.wait(
            "pane_list", session_id=self.project)["panes"]}
        assert panes[self.tab.pane]["codex_instance"] == self.a
        assert "codex_instance" not in panes[self.default_tab.pane]
        assert not any(name in json.dumps(panes) for name in self.names)
        self.say("tabs on an instance, in two projects, beside a Default tab in one directory")

    def sign_out_while_tabs_run(self):
        owner, member, friend = self.owner_page, self.member_page, self.friend_page
        assert "Only the person" in friend.refused("sign_out", self.a, session=self.project)
        # One tab's Codex does not end when asked, and writes the login back.
        self.tab.type(friend, "be stubborn")
        began = time.monotonic()
        member.change("sign_out", self.a)
        # The machine refuses this one, which the server could not know to.
        starts = len(self.events("start"))
        late = owner.add_tab(self.project, self.a)
        for tab in (self.tab, self.other_tab):
            eventually(lambda: not tab.runs(), "a tab to end", 15)
        took = time.monotonic() - began
        shown = owner.shows(self.a, "the sign-out", lambda one: one["state"] == "signed_out", 60)
        done = time.monotonic() - began
        assert shown["running_tabs"] == 0 and "account" not in shown, shown
        assert "signed_in_by_email" not in shown and not shown["signed_in_by_me"], shown
        home = self.home_of(self.a)
        eventually(lambda: not self.left_behind(str(home)), "every process on the login to end", 10)
        for _ in range(20):
            assert not (home / "auth.json").exists(), "the login came back"
            time.sleep(0.05)
        assert self.events("call")[-1]["method"] == "account/logout"
        assert all(event["args"] == ["app-server"] for event in self.events("start")[starts:]), (
            "a tab started during the sign-out")
        if late["status"] == "routed":
            eventually(lambda: owner.terminal_of(self.project, late["pane_id"]).get("status")
                       == SIGNED_OUT, "the late tab to say why it did not start")
            owner.close_tab(self.project, late["pane_id"])
        for tab in (self.tab, self.other_tab):
            tab.ended(owner, SIGNED_OUT)
            assert owner.reboot_refusal(tab) == SIGNED_OUT
        assert "question for the instance" in owner.history(self.tab)
        assert self.default_tab.runs()
        assert member.refused("sign_out", self.a) == "This Codex login is already signed out."
        self.say(f"a sign-out: its tabs ended after {took:.1f} s, one of them by force, the "
                 f"login was gone after {done:.1f} s, and the Default tab went on")

        # Someone else signs in. The conversation goes on with their login.
        friend.sign_in_and_finish(self.a, self.project)
        for tab in (self.tab, self.other_tab):
            tab.reboot(owner)
            assert tab.process["login"] == self.friend.account, tab.process
        assert "resume" in self.tab.process["args"], self.tab.process
        owner.shows(self.a, "two running tabs", lambda one: one["running_tabs"] == 2)
        self.tab.type(owner, "question after the new sign-in")
        eventually(lambda: "Answer to: question after the new sign-in" in owner.history(self.tab),
                   "the resumed conversation")
        self.say("another person signs in, and a rebooted tab resumes its conversation")

    def delete_while_a_tab_runs(self):
        owner = self.owner_page
        owner.sign_in_and_finish(self.b)
        tab = Tab(self, owner, self.project, self.b)
        owner.change("delete", self.b)
        for viewer in (owner, self.member_page, self.friend_page):
            eventually(lambda: not viewer.instance(self.b), "the instance to go")
        tab.ended(owner, MISSING)
        assert owner.reboot_refusal(tab) == MISSING
        deleted = [self.b, self.deleted]
        assert sorted(path.name for path in self.store.iterdir()) == sorted(
            [self.a, *deleted, "instances.json", "instances.lock"])
        # An empty file each, so that a Codex that nobody ended cannot make the
        # directory again and store a login in it.
        assert [(self.store / name).read_bytes() for name in deleted] == [b"", b""]
        assert not self.left_behind(str(self.home_of(self.b)))
        assert "no longer exists" in owner.refused("sign_in", self.b, notice=1)
        owner.close_tab(self.project, tab.pane)
        self.say("a delete ends its tab and removes its directory")

    def reconnect_pages(self):
        for name, project in (("owner", self.project), ("member", None), ("friend", self.project),
                              ("stranger", None)):
            page = Viewer(self, getattr(self, name))
            if project:
                page.attach(project)
            setattr(self, name + "_page", page)
        self.owner_page.attach(self.second)

    def still_running(self, tabs, was):
        """The agents of `tabs` were kept, and count again."""
        self.owner_page.shows(self.a, "the running tabs",
                              lambda one: one["running_tabs"] == len(tabs) - 1, 90)
        assert [tab.process["pid"] for tab in tabs] == was and all(tab.runs() for tab in tabs)
        for tab in tabs:
            eventually(lambda: self.owner_page.terminal(tab)["lifecycle"] == "running",
                       "a tab to be running again")

    def server_restart(self):
        self.tabs = [self.tab, self.other_tab, self.default_tab]
        was = [tab.process["pid"] for tab in self.tabs]
        self.end(self.server)
        self.start_server("server-2.log")
        self.reconnect_pages()
        for viewer in (self.owner_page, self.member_page, self.friend_page):
            shown = viewer.shows(self.a, "the login after the restart",
                                 lambda one: one["state"] == "signed_in")
            assert shown["signed_in_by_email"] == self.friend.email, shown
            assert viewer.view()["online"]
        self.still_running(self.tabs, was)
        assert not self.stranger_page.view()
        self.say("a server restart: the list and the tabs are back after the daemon reconnects")

    def requested_daemon_restart(self):
        self.c = self.add_instance(self.owner_page, "Plover")
        self.member_page.sign_in(self.c)
        was = [tab.process["pid"] for tab in self.tabs]
        self.replace_daemon()
        shown = self.member_page.shows(self.c, "no sign-in", lambda one: one["can_sign_in"])
        assert shown["state"] == "signed_out", shown
        eventually(lambda: not self.left_behind(str(self.home_of(self.c))),
                   "the private Codex of the interrupted sign-in to end", 10)
        self.still_running(self.tabs, was)
        self.say("a requested daemon restart: the tabs go on, a sign-in under way is forgotten")

    def daemon_crash(self):
        was = [tab.process["pid"] for tab in self.tabs]
        self.member_page.sign_in(self.c)
        self.crash_daemon()
        for viewer in (self.owner_page, self.member_page):
            assert viewer.instance(self.a), "the last list stays"
            assert viewer.refused("sign_in", self.c, notice=1) == (
                f"{HOST} is offline. Nothing was changed.")
        self.start_daemon()
        eventually(lambda: self.owner_page.view()["online"], "the machine online")
        self.still_running(self.tabs, was)
        self.say("a daemon crash: offline changes are refused, and the tabs are taken back")

    def cleared(self, viewer):
        view = eventually(lambda: not (view := viewer.view())["accessible"] and view,
                          "the view to be cleared")
        assert view["instances"] == [] and "owner_email" not in view, view

    def signed_out_by_server(self, instance, *tabs):
        self.owner_page.shows(instance, "the login signed out",
                              lambda one: one["state"] == "signed_out")
        home = self.home_of(instance)
        assert not (home / "auth.json").exists()
        eventually(lambda: not self.left_behind(str(home)), "its processes to end", 10)
        for tab in tabs:
            tab.ended(self.owner_page, SIGNED_OUT)

    def sign_out_is_over(self):
        """Nobody can sign in before that. A Codex on its way out could still
        store the earlier login."""
        eventually(lambda: "closing" not in self.record(self.a), "the end of the sign-out", 30)

    def share_revoked(self):
        """What counts is whether a project that is left is on this machine."""
        assert self.owner_page.instance(self.a)["signed_in_by_email"] == self.friend.email
        # One on another machine of the same owner.
        elsewhere = str(uuid.uuid4())
        machine, daemon = self.crafted_daemon("elsewhere-host", project=elsewhere)
        self.owner_page.send("start_machine_project_cli", machine_id=machine, project_id=elsewhere,
                             all_instances=True)
        start = daemon.wait("start_project_cli", project_id=elsewhere)
        daemon.send("project_runtime_started", request_id=start["request_id"],
                    project_id=elsewhere, success=True)
        self.share_project(self.friend, elsewhere)
        # One of two on this machine.
        self.share_project(self.friend, self.second)
        self.unshare_project(self.friend, self.second)
        time.sleep(2)
        assert self.owner_page.instance(self.a)["state"] == "signed_in"
        assert self.tab.runs() and self.other_tab.runs()
        # The last one here.
        self.unshare_project(self.friend)
        self.cleared(self.friend_page)
        self.signed_out_by_server(self.a, self.tab, self.other_tab)
        assert self.default_tab.runs()
        assert self.friend_page.refused("sign_in", self.a, session=self.project,
                                        notice=1) == NO_ACCESS
        self.unshare_project(self.friend, elsewhere)
        daemon.close()
        self.say("a revoked share: the login stays with another project on this machine, and ends "
                 "with the last one, whatever is shared elsewhere")

    def membership_removed(self):
        self.member_page.sign_in_and_finish(self.a)
        self.member_page.sign_in(self.c)
        self.remove_member(self.member)
        self.cleared(self.member_page)
        self.signed_out_by_server(self.a)
        self.signed_out_by_server(self.c)
        self.owner_page.shows(self.c, "no sign-in", lambda one: "signing_in" not in one)
        assert self.member_page.refused("sign_in", self.a, notice=1) == NO_ACCESS
        self.say("a removed membership: login signed out, sign-in under way cancelled")

    def account_suspended(self):
        self.add_member(self.member)
        self.member_page.sign_in_and_finish(self.a)
        self.set_status(self.member, "suspended")
        self.signed_out_by_server(self.a)
        self.cleared(self.member_page)
        self.member_page.wait("authentication_failed")
        starts = len(self.events("start"))
        self.member_page.send("change_codex_instance", machine_id=self.machine, request_id="late",
                              action={"type": "sign_in", "instance_id": self.a, "notice": 1})
        time.sleep(1)
        assert len(self.events("start")) == starts, "a suspended person started a sign-in"
        assert not self.member_page.last("codex_instance_receipt", accepted=True, request_id="late")
        self.set_status(self.member, "active")
        self.member.token = self.api("/auth/login", {"email": self.member.email,
                                                     "password": self.member.password})["token"]
        self.member_page = Viewer(self, self.member)
        self.member_page.shows(self.a, "the machine again", lambda one: one["can_sign_in"])
        self.say("a suspended account: view cleared and login signed out")

    def pane_host_of_an_earlier_login(self):
        """A pane host that outlived its login is not another person's tab.

        A sign-out ends such hosts as well. So this puts the next login in place
        by hand, as if a sign-out and a sign-in had passed the host by.
        """
        self.share_project(self.friend)
        self.member_page.sign_in_and_finish(self.a)
        self.tab.reboot(self.owner_page)
        old = self.tab.process
        assert old["login"] == self.member.account, old
        self.crash_daemon()
        assert runs(old["pid"]), "the pane host does not need the daemon"
        home = self.home_of(self.a)
        self.record(self.a, sign_in=secrets.token_hex(16), signed_in_by=self.friend.id,
                    account={"email": self.friend.chatgpt, "plan": "pro"})
        login = json.loads((home / "auth.json").read_text())
        login["tokens"]["account_id"], login["email"] = self.friend.account, self.friend.chatgpt
        (home / "auth.json").write_text(json.dumps(login))
        self.start_daemon()
        self.tab.started(self.owner_page)
        assert self.tab.process["login"] == self.friend.account, self.tab.process
        assert "resume" in self.tab.process["args"], self.tab.process
        eventually(lambda: not runs(old["pid"]) and not runs(old["child"]), "the old tab to end")
        self.say("a pane host from an earlier login is ended, and the tab resumed on the new one")

    def daemon_ends_during_a_sign_out(self):
        """An accepted sign-out is finished, whatever becomes of the daemon."""
        owner, home = self.owner_page, self.home_of(self.a)
        came_late = False
        for how in ["killed"] * 5 + ["replaced"]:
            if how == "killed" and came_late:
                continue
            if owner.instance(self.a)["state"] == "signed_out":
                self.member_page.sign_in_and_finish(self.a)
                self.tab.reboot(owner)
            # This keeps the sign-out from being done at once.
            self.tab.type(owner, "be slow")
            starts, late = len(self.events("start")), len(self.events("late"))
            owner.change("sign_out", self.a)
            if how == "killed":
                self.crash_daemon()
                assert (home / "auth.json").exists() and self.tab.runs()
                assert self.record(self.a)["closing"]["what"] == "sign_out"
                self.start_daemon()
                eventually(lambda: owner.view()["online"], "the machine online")
            else:
                self.replace_daemon()
            new = owner.add_tab(self.project, self.a)
            owner.shows(self.a, "the sign-out", lambda one: one["state"] == "signed_out")
            eventually(lambda: not self.left_behind(str(home)), "every process on it to end", 20)
            # If its pane host was not in time to end it, it has stored its login.
            # For ten seconds the next daemon removes whatever comes back.
            came_late |= how == "killed" and len(self.events("late")) > late
            self.sign_out_is_over()
            for _ in range(20):
                assert not (home / "auth.json").exists(), "the login came back"
                time.sleep(0.05)
            assert owner.instance(self.a)["state"] == "signed_out"
            self.tab.ended(owner, SIGNED_OUT)
            if new["status"] == "routed":
                eventually(lambda: owner.terminal_of(self.project, new["pane_id"]).get("status")
                           == SIGNED_OUT, "the new tab to say why it did not start")
                owner.close_tab(self.project, new["pane_id"])
            tabs = [event for event in self.events("start")[starts:] if "pane" in event]
            assert not any(event["home"] == str(home) for event in tabs), tabs
        assert came_late, "none of these stored a login after the crash"
        self.say("a sign-out is finished by the next daemon, after a crash and after a "
                 "replacement, and no tab starts meanwhile")

    def codex_outlives_its_daemon(self):
        """Nobody ends this Codex, and it brings a signed-out login back for ever."""
        owner, home = self.owner_page, self.home_of(self.a)
        login = home / "auth.json"

        def left_alone():
            self.member_page.sign_in_and_finish(self.a)
            self.tab.reboot(owner)
            self.tab.type(owner, "never end")
            owner.change("sign_out", self.a)
            self.crash_daemon()
            self.start_daemon()
            owner.shows(self.a, "the sign-out", lambda one: one["state"] == "signed_out")
            return self.tab.runs()

        # Its pane host may be just in time to end it.
        if not any(left_alone() for _ in range(5)):
            raise RuntimeError("Each of these was ended by its pane host")
        old, starts = self.tab.process, len(self.events("start"))
        try:
            self.sign_out_is_over()
            until, came_back = time.monotonic() + 12, 0
            while time.monotonic() < until:
                came_back += login.exists()
                assert owner.instance(self.a)["state"] == "signed_out", "the login is used again"
                time.sleep(0.05)
            assert came_back and runs(old["pid"]), "this has not tried anything"
            new = owner.add_tab(self.project, self.a)
            if new["status"] == "routed":
                eventually(lambda: owner.terminal_of(self.project, new["pane_id"]).get("status")
                           == SIGNED_OUT, "the new tab to say why it did not start")
                owner.close_tab(self.project, new["pane_id"])
            started = [one for one in self.events("start")[starts:] if "pane" in one]
            assert not any(one["home"] == str(home) for one in started), started
        finally:
            for pid in (old["pid"], old["child"]):
                if runs(pid):
                    os.kill(pid, signal.SIGKILL)
            if owner.instance(self.a)["state"] != "signed_out":
                owner.ask("sign_out", self.a)
            owner.shows(self.a, "the sign-out", lambda one: one["state"] == "signed_out")
            self.sign_out_is_over()
            eventually(lambda: not login.exists(), "the login to be removed again")
            eventually(lambda: not self.left_behind(str(home)), "every process on it to end")
        self.say("a Codex that nobody ended writes its login back, and nothing uses it")

    def daemon_started_in_a_tab(self):
        """The machine's own login is not that of the tab somebody typed in."""
        home = self.home_of(self.a)
        self.end(self.daemon)
        self.start_daemon(CODEX_HOME=str(home), CODEX_ACCESS_TOKEN="", CODEX_API_KEY="",
                          CODEX_SQLITE_HOME=str(home.parent / "sqlite"))
        eventually(lambda: self.owner_page.view()["online"], "the machine online")
        tab = Tab(self, self.owner_page, self.second)
        assert tab.process["login"] == "account-default", tab.process
        env = dict(tab.process["env"])
        assert not env.pop("CODEX_SQLITE_HOME").startswith(str(self.store)), tab.process
        assert not any(env.values()), tab.process
        self.say("a daemon started in a tab on an instance keeps the machine's own login")

    def access_lost_while_the_machine_is_away(self):
        self.member_page.sign_in_and_finish(self.a)
        # The daemon ends these. The next one starts them again, one after the
        # other, and so some of them maybe only after another sign-in.
        for project, instance in ((self.project, self.a), (self.project, None),
                                  (self.second, self.a)):
            Tab(self, self.owner_page, project, instance).known()
        self.end(self.daemon)
        assert not self.left_behind(), "a stopped daemon leaves no Codex behind"
        eventually(lambda: not self.owner_page.view()["online"], "the machine offline")
        self.remove_member(self.member)
        self.cleared(self.member_page)
        assert (self.home_of(self.a) / "auth.json").exists()
        self.start_daemon()
        self.signed_out_by_server(self.a)
        self.say("a membership removed while the machine is away: signed out at its first report")

    def login_gone_before_access_ends(self):
        """Access ends when the login is already gone, or on its way out.

        The daemon then answers the server that there is nothing to sign out.
        That must neither leave a login behind nor be asked for again and again.
        """
        def let_in():
            self.add_member(self.member)
            eventually(lambda: self.member_page.view()["accessible"], "the member's view")

        let_in()
        self.member_page.sign_in_and_finish(self.a)
        tab = Tab(self, self.owner_page, self.project, self.a)
        other = Tab(self, self.owner_page, self.second, self.a)
        # Codex's own /logout. The daemon takes ten seconds to be sure of it.
        tab.type(self.owner_page, "/logout")
        self.remove_member(self.member)
        self.signed_out_by_server(self.a, other)
        eventually(lambda: self.owner_page.terminal(tab)["lifecycle"] == "exited", "the tab's end")
        self.sign_out_is_over()
        # Signed out by its person, while its tab takes its time to end.
        let_in()
        self.member_page.sign_in_and_finish(self.a)
        tab = Tab(self, self.owner_page, self.project, self.a)
        tab.type(self.owner_page, "be stubborn")
        self.member_page.change("sign_out", self.a)
        self.remove_member(self.member)
        self.signed_out_by_server(self.a, tab)
        ending = "ending the Codex login of a person who lost access"
        asked = self.log(self.server_log).count(ending)
        time.sleep(8)
        assert self.log(self.server_log).count(ending) == asked, "the server keeps asking"
        # Only the one that came while the sign-out was still at work.
        refused = self.log(self.server_log).count("a machine refused to end a Codex login")
        assert refused <= 1, refused
        self.say(f"access that ends after the login did: the server asked {asked} times so far, "
                 "and does not ask again")

    def tokens_refreshed_in_tabs(self):
        """A login that Codex stores anew is the same login, and no tab ends."""
        owner, login = self.owner_page, self.home_of(self.a) / "auth.json"
        self.member_page.sign_in_and_finish(self.a)
        tabs = [Tab(self, owner, project, self.a) for project in (self.project, self.second)]
        owner.shows(self.a, "two running tabs", lambda one: one["running_tabs"] == 2)
        starts, sent, count = len(self.events("start")), len(owner.messages), 0
        # The daemon looks every five seconds.
        until = time.monotonic() + 12
        while time.monotonic() < until:
            for tab, how in zip(tabs, ("refresh as 0.160", "refresh as 0.179")):
                tab.type(owner, how)
                count += 1
        eventually(lambda: len(self.events("refreshed")) == count, "the last refresh")
        # A refresh on a full disk. Codex then says that nobody is signed in.
        kept = login.read_text()
        login.write_text("")
        until = time.monotonic() + 20
        while time.monotonic() < until:
            assert all(tab.runs() for tab in tabs), "an empty login ended a tab"
            time.sleep(0.05)
        login.write_text(kept)
        # The daemon has noticed, and Codex has said whose login that is.
        stored = divmod(login.stat().st_mtime_ns, 10 ** 9)
        eventually(lambda: (self.record(self.a).get("login_file") or {}).get("modified")
                   == list(stored), "the daemon to know the refreshed login", 90)
        for message in owner.messages[sent:]:
            if message["type"] == "codex_instances" and message["machine_id"] == self.machine:
                one, = message["view"]["instances"]
                assert one["state"] == "signed_in" and one["running_tabs"] == 2, one
                assert one["signed_in_by_email"] == self.member.email, one
        for tab in tabs:
            tab.type(owner, "still here")
            assert tab.runs() and owner.terminal(tab)["lifecycle"] == "running"
        assert not any("pane" in event for event in self.events("start")[starts:])
        self.say(f"{count} token refreshes in two tabs, then an empty login for 20 s: both tabs go "
                 "on, on the same person's login")

    def logout_in_a_tab(self):
        """Codex's own /logout in one tab signs the instance out for all of them."""
        owner, home = self.owner_page, self.home_of(self.a)
        login = home / "auth.json"
        self.member_page.sign_in_and_finish(self.a)
        tab, other = [Tab(self, owner, project, self.a).known()
                      for project in (self.project, self.second)]
        default = Tab(self, owner, self.project)
        kept = login.read_text()
        # It has the login in memory, and stores it on its way out.
        other.type(owner, "store it last")
        starts, began = len(self.events("start")), time.monotonic()
        tab.type(owner, "/logout")
        shown = owner.shows(self.a, "a missing login", lambda one: one["state"] == "unknown")
        assert shown["signed_in_by_email"] == self.member.email, shown
        eventually(lambda: not other.runs(), "the other tab to end", 40)
        took = time.monotonic() - began
        assert self.events("late"), "it has not tried to bring the login back"
        other.ended(owner, SIGNED_OUT)
        shown = owner.shows(self.a, "the sign-out", lambda one: (
            one["state"] == "signed_out" and one["running_tabs"] == 0))
        assert "account" not in shown and "signed_in_by_email" not in shown, shown
        sent = len(owner.messages)
        self.sign_out_is_over()
        assert not login.exists() and not self.left_behind(str(home))
        for one in (tab, other):
            assert owner.terminal(one)["lifecycle"] == "exited"
            assert owner.reboot_refusal(one) == SIGNED_OUT
        # It is final, whoever stores it once more.
        login.write_text(kept)
        eventually(lambda: not login.exists(), "the login to be removed again")
        for message in owner.messages[sent:]:
            if message["type"] == "codex_instances" and message["machine_id"] == self.machine:
                assert message["view"]["instances"][0]["state"] == "signed_out", message
        assert not any("pane" in event for event in self.events("start")[starts:])
        assert "store it last" in owner.history(other) and default.runs()
        # The same person may sign in again, and both go on.
        self.member_page.sign_in_and_finish(self.a)
        for one in (tab, other):
            one.reboot(owner)
            assert "resume" in one.process["args"], one.process
            assert one.process["login"] == self.member.account, one.process
        self.say(f"a logout inside one tab: the other one ended after {took:.0f} s, its login did "
                 "not come back, and both go on after a new sign-in")

    def older_versions(self):
        """A daemon and a page from before Codex instances."""
        older, daemon = self.crafted_daemon("older-host")
        owner = self.owner_page
        view = eventually(lambda: owner.view(older), "a view of the older machine")
        assert view["online"] and not view["supported"] and not view["can_add"], view
        assert view["instances"] == [], view
        text = "older-host runs an older APAS without Codex instances. Reboot older-host to " \
               "update it."
        assert owner.refused("add", name="Nowhere", machine=older) == text
        refused = owner.add_tab(self.project, self.a, older)
        assert refused["status"] == "failed" and refused["error"] == text, refused
        time.sleep(1)
        assert not any("codex" in message["type"] for message in daemon.messages), daemon.messages
        daemon.close()

        page = Viewer(self, self.owner, codex=False)
        page.attach(self.project)
        page.send("change_codex_instance", machine_id=self.machine, request_id="older",
                  action={"type": "delete", "instance_id": self.a})
        assert "did not negotiate" in page.wait("error")["message"]
        assert owner.instance(self.a)
        # Such a page creates Default tabs, as before.
        tab = Tab(self, page, self.project)
        assert tab.process["login"] == "account-default"
        self.say("an older daemon and an older page are sent nothing and offered Default")

    def crafted_daemon(self, hostname, *capabilities, project=None):
        """A machine of the owner whose daemon is this test."""
        machine_id, daemon = str(uuid.uuid4()), Socket(self.port, "/ws/daemon")
        machine = dict(machine_id=machine_id, hostname=hostname, os="linux", arch="x86_64",
                       daemon_version="26.12.1")
        project = dict(project_id=project or self.project, name="work", path="/crafted/work",
                       is_running=False)
        daemon.send("register", token=self.owner.token, machine=machine, projects=[project],
                    capabilities=["project_policy_v1", "project_instances_v1", *capabilities])
        daemon.wait("registered")
        return machine_id, daemon

    def sign_in_nobody_asked_for(self):
        """A machine's owner cannot make a member finish a sign-in they never started.

        Whoever types a code on OpenAI's page gives that login to the machine
        that asked for it.
        """
        machine, daemon = self.crafted_daemon("crafted-host", CAPABILITY)
        self.api("/cluster/members", {"email": self.member.email,
                                      "allowed_machine_ids": [self.machine, machine]},
                 self.owner.token)
        code, instance = "CRAF-TED42", "00000000c0de"
        expires = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 600))
        daemon.send("codex_instances", report={"instances": [dict(
            instance_id=instance, name="Crafted", state="signed_out", running_tabs=0,
            pending=dict(requested_by=self.member.id, code=dict(
                verification_url="https://auth.openai.com/codex/device", user_code=code,
                expires_at=expires)))]})
        try:
            shown = eventually(lambda: (self.member_page.view(machine) or {}).get("instances"),
                               "the crafted list")[0]
            assert not shown.get("signing_in", {}).get("mine"), "the member is offered Continue"
            assert code not in json.dumps(self.member_page.messages), "the member is shown a code"
            asked = daemon.wait("codex_instance")["command"]
            assert asked["action"] == {"type": "cancel_sign_in", "instance_id": instance}, asked
        finally:
            daemon.close()
            self.remove_member(self.member)
        self.say("a machine cannot show a person a code they did not ask for")

    def audit_history(self, lost_access):
        """What was done, and whose login ended with their access."""
        rows = self.audit()
        assert all(row["target"] == ("cluster", self.owner.id) for row in rows), rows
        assert all(row["machine_id"] == self.machine for row in rows), rows
        for row in rows:
            assert re.fullmatch("[0-9a-f]{12}", row["instance_id"]), row
        starts = self.audit("codex_instance_sign_in_started")
        assert starts and all(row["notice"] == 1 for row in starts), starts
        completed = [row["actor"] for row in self.audit("codex_instance_signed_in")]
        assert completed == [person.id for person in self.logins], completed
        assert {row["actor"] for row in self.audit("codex_instance_added")} == {self.owner.id}
        ended = [row for row in self.audit("codex_instance_signed_out") if "source" in row]
        assert all(row["source"] == "access_ended" for row in ended), ended
        assert {row["user_id"] for row in ended} == {person.id for person in lost_access}, ended
        self.say(f"{len(rows)} audit rows, {len(ended)} of them for automatic sign-outs")

    def end_everything(self):
        self.end(self.daemon)
        self.end(self.server)
        # This process, its parent, and nothing else.
        known = {1, os.getpid()}

        def others():
            pids = [int(path.name) for path in Path("/proc").iterdir() if path.name.isdigit()]
            return [(pid, Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ")[:200])
                    for pid in pids if pid not in known and runs(pid)]
        eventually(lambda: not others(), "every process to end", 20)
        self.say("no process is left behind")

    # ---- What must be said nowhere ----------------------------------------

    def search(self, when):
        """Look for every secret in every file there is, but the few that keep it."""
        known = {}
        for event in self.events("secret"):
            known[event["value"]] = event["kind"]
        known |= {self.default_token: "default token", self.override: "override token"}
        # Of names and emails the part that was drawn, which no file writes in
        # another way than it is.
        known |= {name.split()[-1]: "name" for name in self.names}
        people = [self.owner, self.member, self.friend, self.stranger]
        known |= {person.chatgpt.partition("@")[0]: "ChatGPT email" for person in people}
        known |= {person.email.partition("@")[0]: "APAS email" for person in people}
        listed = self.store / "instances.json"
        found, sizes, kept = [], {}, set()
        for path in self.root.rglob("*"):
            if not path.is_file() or path.is_symlink() or self.control in path.parents \
                    or path.parent == self.root / "bin":
                continue
            data = path.read_bytes()
            sizes[path] = len(data)
            if path.name.startswith("server-"):
                # The one line that has always named an account.
                data = b"".join(line for line in data.splitlines(True)
                                if b"Account created by self-signup" not in line)
            for value, kind in known.items():
                count = data.count(value.encode())
                if not count:
                    continue
                allowed = (
                    # A login is in its own file, with its owner's email.
                    path.name == "auth.json" and kind in ("token", "ChatGPT email", "default token")
                    or path == listed and kind in ("name", "ChatGPT email")
                    # Accounts are what this database is for.
                    or path.name.startswith("apas.db") and kind == "APAS email")
                if allowed:
                    kept.add(kind)
                else:
                    found.append(f"{kind} {count} times in {path.relative_to(self.root)}")
        logs = [path for path in sizes if path.suffix == ".log"]
        # A search that finds nothing where something is, or an empty log, would
        # prove nothing. By default the daemon says little.
        assert {"name", "APAS email", "default token"} <= kept, kept
        assert any("pane-host-logs" in path.parts for path in logs), logs
        assert sizes[self.root / "server-1.log"] > 1000 and sizes[self.root / "daemon-1.log"] > 100
        assert not found, "Found " + when + ":\n" + "\n".join(sorted(found))
        self.say(f"no code, token, name or email in {len(sizes)} files, {len(logs)} of them logs "
                 f"of {sum(map(sizes.get, logs)) // 1024} KiB, {when}")

    def what_people_were_sent(self):
        codes = [event["value"] for event in self.events("secret") if event["kind"] == "code"]
        receipts = {}
        for person in (self.owner, self.member, self.friend, self.stranger):
            for viewer in person.viewers:
                sent = json.dumps(viewer.messages, ensure_ascii=False)
                for code in codes:
                    if code in sent:
                        receipts.setdefault(code, set()).add(person.name)
                if viewer.codex and person is not self.stranger:
                    continue
                secrets_known = self.names + [one.chatgpt for one in
                                              (self.owner, self.member, self.friend)]
                assert not any(value in sent for value in secrets_known), "a page was told a name"
                assert not viewer.last("codex_instances")
        assert set(receipts) == set(codes) and all(len(one) == 1 for one in receipts.values()), (
            "a code reached somebody else", receipts)
        for viewer, request in self.requests:
            answers = [message for message in viewer.messages
                       if message.get("request_id") == request]
            assert len(answers) == 1, answers
        self.say(f"{len(codes)} codes reached one person each, {len(self.requests)} requests were "
                 "answered once, and a stranger and an older page were told nothing")


# Runs as process 1 of the new namespaces, and so takes in what is orphaned. The
# test itself has no privileges.
SETUP = r'''set -e
ip link set lo up
mount --bind "$1" /mnt
cd /mnt
for folder in /tmp /var/tmp /dev/shm /var/lib/apas "/run/user/$(id -u)" "$2"; do
    [ -d "$folder" ] || continue
    empty="/mnt/elsewhere/$(echo "$folder" | tr / _)"
    mkdir -p "$empty"
    chmod 700 "$empty"
    mount --bind "$empty" "$folder"
done
shift 2
set +e
setpriv --inh-caps=-all --ambient-caps=-all --bounding-set=-all \
    /usr/bin/python3 -u /mnt/bin/test.py --inside "$@"
exit $?
'''


def outside(options):
    binaries = {"apas": options.cli or options.bin_dir / "apas",
                "apas-server": options.server or options.bin_dir / "apas-server"}
    groups, failed = options.only or GROUPS, []
    with tempfile.TemporaryDirectory(prefix="apas-codex-", dir=options.work_dir) as folder:
        folder = Path(folder).resolve()
        for name, path in {**binaries, "test.py": __file__}.items():
            shutil.copy(path, folder / name)
        signal.signal(signal.SIGTERM, lambda *_: sys.exit("Stopped"))
        processes, deadline = {}, time.monotonic() + options.limit
        try:
            for group in groups:
                root = folder / group
                (root / "bin").mkdir(parents=True)
                for name in (*binaries, "test.py"):
                    os.link(folder / name, root / "bin" / name)
                # Everything ends with this process, also when it is killed.
                command = ["setpriv", "--pdeathsig", "KILL", "unshare", "--map-current-user",
                           "--keep-caps", "--mount", "--net", "--pid", "--fork", "--kill-child",
                           "--mount-proc", "sh", "-c", SETUP, "sh", str(root), str(Path.home()),
                           "--trace", options.trace, "--tail", str(options.tail), "--only", group]
                process = processes[group] = subprocess.Popen(
                    command, env={"PATH": "/usr/sbin:/usr/bin:/sbin:/bin"}, text=True,
                    errors="replace", stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT)
                process.reader = threading.Thread(target=show, args=(group, process.stdout))
                process.reader.start()
            for group, process in processes.items():
                try:
                    code = process.wait(timeout=max(deadline - time.monotonic(), 0))
                except subprocess.TimeoutExpired:
                    code = f"not finished after {options.limit} s"
                if code:
                    failed.append(f"{group} ({code})")
            elsewhere = sorted({str(path.relative_to(path.parents[1])) for path in
                                folder.glob("*/elsewhere/*/*")})
            print("Written outside the given directories, to stand-ins:",
                  ", ".join(elsewhere) or "nothing")
        finally:
            # Ends every process of the namespaces with it.
            for process in processes.values():
                process.kill()
                process.wait()
                process.reader.join()
            for group in processes if options.keep else ():
                shutil.copytree(folder / group, options.keep / group, dirs_exist_ok=True,
                                symlinks=True,
                                ignore=shutil.ignore_patterns("bin", "tmux-*", "*.sock"))
    print("FAILED: " + ", ".join(failed) if failed else f"{len(groups)} groups passed")
    return bool(failed)


def show(group, output):
    for line in output:
        sys.stdout.write(f"{group}: {line}")
        sys.stdout.flush()


def inside(options):
    test = Test(Path("/mnt"), options.trace)
    try:
        test.run(*options.only)
    except BaseException:
        for log in sorted(Path("/mnt").glob("*.log")):
            print(f"---- {log.name}\n" + log.read_text(errors="replace")[-options.tail:])
        raise


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--bin-dir", type=Path,
                        default=Path(__file__).resolve().parents[1] / "target/debug")
    parser.add_argument("--cli", type=Path, help="Another apas, such as the static release build")
    parser.add_argument("--server", type=Path, help="Another apas-server")
    parser.add_argument("--work-dir", default="/var/tmp", help="A directory on a local disk")
    parser.add_argument("--trace", default="trace", metavar="LEVEL",
                        help="RUST_LOG in the second half, or default to leave it unset")
    parser.add_argument("--only", action="append", choices=GROUPS,
                        help="One group of scenarios. Can be repeated")
    parser.add_argument("--limit", type=int, default=600, help="Seconds until it gives up")
    parser.add_argument("--keep", type=Path, help="Copy what was written to this directory")
    parser.add_argument("--tail", type=int, default=4000, help=argparse.SUPPRESS)
    parser.add_argument("--inside", action="store_true", help=argparse.SUPPRESS)
    arguments = parser.parse_args()
    sys.exit(inside(arguments) if arguments.inside else outside(arguments))
