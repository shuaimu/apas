# APAS - Autonomous Programming Agent System

APAS builds web apps on your own machine and runs coding agents against your
projects. Work from a browser, a phone or the CLI.

**Apps** turns a brief into a React app with a working preview and SQLite
storage. Bring a model API key or a local model, try changes on your phone,
then download the source, open a draft PR or run the app on your computer.
You can try the [feedback board](#build-an-app) without any model account.

A project is any directory with an `.apas` file. The work happens in **panes**,
each hosting one agent. You create a pane, talk to it, reboot it, and close it.
Each interactive pane acts on your instructions independently.

The CLI owns the panes and worktrees on your machine, a server brokers project
and session state, and the web UI gives you the pane tabs, the conversation and
terminal views, the project overview, and the diff and pull-request handoffs.

> **Managed team mode was removed.** Four coordinating roles (Manager, Tech
> Lead, Developer, Reviewer) used to pass work to each other through
> `project_goal.md`, `team-todo.md`, and `.apas-team.jsonl`. If you find a
> reference to those files, to a team role, to the TODO queue, or to
> `apas mcp-server` in an old checkout or an old doc, it is stale. Some `.apas`
> files still carry `team_enabled` or `managed: true`; both are ignored and load
> as ordinary panes.

## Features

- **Apps** builds, checks and repairs a web app on your hardware. You choose
  when to change the app, how many model calls to allow and what to release.
- **Terminal panes**: each pane runs a provider's real interactive TUI on a pty
  and streams it to the browser, so you get the CLI exactly as it ships
- **CLI tasks** let scripts and other agents start a Codex or Claude tab,
  collect a reply and send a follow-up in the same conversation
- **Claude, Codex, OpenCode, Antigravity, and OMP**, plus Claude against a DeepSeek backend
- **Read it as a conversation**: a per-pane toggle swaps the live terminal for a
  structured transcript, recovered from the provider's own session files
- **Drive it from a phone**: type into the conversation view and answer an
  agent's questions there, which is the practical way to work when an xterm is
  not
- **Isolated worktrees**: give a pane its own git branch and review its diff
- **Your own cluster**: register machines, start and stop projects, and share
  compute with collaborators
- **Live updates**: pane state, diffs, and terminal output stream over WebSockets

## Installation

### Quick install

```bash
curl -sSL https://raw.githubusercontent.com/shuaimu/apas/master/install.sh | bash
```

This clones and builds from source into `~/.local/bin/`, installing Rust via
rustup if it is missing.

The CLI ships as a **static musl** binary so that a self-update never leaves it
depending on the build machine's glibc. Building it the way it ships needs the
musl target and a musl C compiler:

```bash
rustup target add x86_64-unknown-linux-musl   # aarch64-… on ARM
sudo apt-get install -y musl-tools

cargo build --release --target x86_64-unknown-linux-musl -p apas
```

If the musl toolchain is missing, both `install.sh` and the self-updater fall
back to a glibc build, so an update can never brick the binary.

### Update

```bash
apas update
```

A normal project launch also checks for a newer version and installs it before
starting. Task and Apps commands skip the update check.

A **daemon**, though, is replaced only when you ask. It now hosts every project
on the machine as a supervised task, so replacing it means stopping all of them
and starting them again. Use **Reboot to update** on the Machines page, which
applies any pending update first and then restarts. Each machine shows the
version its daemon reports, so a host that has fallen behind is visible rather
than silent.

## Getting started

```bash
# 1. Point the CLI at a server and sign in.
apas config set server wss://apas.mpaxos.com
apas login

# 2. Register a project. This exits immediately; it does not start anything.
cd /path/to/your/project
apas

# 3. Open the web UI, find the project on the Machines page, and start it.
#    Then add a pane and talk to it.
```

Running `apas` in a directory **registers the project and exits**. It does not
open a terminal UI, and it does not start the project. A host runs **one APAS
instance per user**, and projects are started from the web. Running `apas` in a
directory that is not yet a project creates and registers it.

`apas --attach` opens a local terminal UI for a project already running on the
host. It is the fallback for when the web is unreachable and shows little beyond
pane names.

### Accounts

Registration needs either an **invitation**, which an administrator issues and
which works with any address, or an email address in a domain the deployment
has opened for self-signup. The signup page states which applies.

## Build an app

Use an APAS server, web UI and CLI that support Apps. On the machine where
you want to keep the app, sign in with your APAS account. You need Node.js
24 or newer, npm and a system that can run sandboxed Chromium. Use a regular
user account and a private directory on local disk. If your home directory is
on a network drive, set `APAS_APPS_HOME` to the same private local directory
in each terminal before running Apps commands.

```bash
apas login
apas apps setup
apas apps
```

Setup installs the pinned builder dependencies and Chromium. Run it again
after a CLI update if prompted. Leave `apas apps` running and open **Apps**
in the APAS sidebar or visit `/code/apps` in a browser signed in to the
same account. No project registration or inbound port is needed.

Choose **Use example** to try a feedback board. Add a request, vote on it
and reload. In **Code**, edit the heading in `App.tsx` or change
`styles.css` and choose **Check and save**. This whole path works without
an AI or GitHub account.

### Connect your accounts

Leave the host running and open a second terminal on the same machine.
Run whichever commands you need. Replace `MODEL` with a model available to your
account and `OWNER/REPO` with an existing GitHub repository.

```bash
apas apps connect openai --model MODEL
apas apps connect anthropic --model MODEL
apas apps connect local --model MODEL
apas apps connect github --repo OWNER/REPO
```

Paste keys at the hidden prompt. APAS saves them on that machine for the
signed-in server and account. Keys are stored in a plaintext file with
owner-only permissions. Use a trusted OS account. The provider bills API
usage directly. An interactive coding-agent subscription does not supply
an API key here.
The local option expects an OpenAI-compatible chat endpoint at
`http://127.0.0.1:11434/v1/chat/completions`. Use `--url` to choose another
loopback port. Use `--id` to name multiple models from one provider.

For GitHub, use a repository-scoped token with Contents and Pull requests
write access. Repeat `--repo` to allow additional repositories. Reconnecting
replaces the saved list. **Connections** shows available models and
repositories. Refresh there to see changes. `apas apps disconnect NAME`
removes a saved connection, for example `apas apps disconnect github`.
Revoke the key with the provider if it should no longer work elsewhere.

### Build, review and release

1. Give the app a name and a brief, for example “Build a feature request
   board with voting, status filters and an add-request form.” Choose your
   model and a limit of one to three calls, including repairs. Select
   **Build app**. You can stop the build. An in-flight request may still be
   billed.
2. Try **Preview** with sample records. Ask for a change such as “Let me
   search by title.” APAS compiles the candidate, drives desktop and phone
   layouts in Chromium and feeds failures back within the limit you chose.
   Previous checks stay in force unless you explicitly retire one.
3. Review **Checks** and **Code**. **Versions** lets you inspect or restore
   earlier code. Failed builds leave the last working version in place.
   Restoring keeps your preview records and leaves deployments alone.
4. In **Release**, download a ZIP and run `node server.mjs` in the unpacked
   directory, or deploy privately on the app host. For a deployment, choose
   **Show private link**. Anyone on that computer with the link can edit
   the deployed data. The link only works on that computer. Stopping the
   host stops its deployments. Their separate SQLite files survive a restart.
5. Optionally, publish to a configured GitHub repository with an initial
   commit. APAS puts the project under `apps/<app-id>/` on a new branch and
   opens a draft PR. This can run repository CI. Review before merging.
   To continue in a regular APAS project, unpack the ZIP in a fresh directory
   and run `apas` there. Work in that copy is independent of Apps history.

This first stack supports React and TypeScript with a fixed Node.js backend
and one JSON document of up to 128 KiB per app. Use disposable test data.
The APAS server relays requests, code and preview data. The selected model
receives your brief, source, sample data, checks and repair context. Saved
records stay out of model requests and exports. Keep secrets out of prompts,
code and samples. Review generated code and check behavior yourself before
using it with real data. Public hosting, arbitrary backend code and
multi-user app accounts are outside this first version.

## Run a task from a script or another agent

A Claude agent with shell access can use `apas run` to open a Codex tab.
Start the project in APAS first. The server, project host and calling CLI
must support tasks. The host needs the provider installed and signed in.
Codex tasks require a Linux host so APAS can identify the exact conversation
when several tabs use the same directory. They use the machine's own Codex
login. `--provider claude` also works.

From the project directory, after `apas login`, this example uses `jq` to
keep the task ID across commands.

```bash
set -e
task=$(apas run --provider codex --prompt "Review the failing tests" --json)
id=$(jq -er '.task_id' <<<"$task")
apas status "$id" --json
apas wait "$id" --turn 1 --timeout 600 --json

apas resume "$id" --prompt "Fix the failure and rerun the tests" --json
apas wait "$id" --turn 2 --timeout 900 --json
```

To interrupt a running turn, use `apas stop "$id" --json`. A `stopping`
response acknowledges the request. Use `wait` to see how the turn ended.
APAS sends Escape after the provider records the prompt. If the provider
never confirms the interrupt, `status` and `wait` report an error after
30 seconds. Inspect the tab before acting again. This can happen when
Claude restores a prompt before emitting its first token.
The tab stays in the project. You can resume a completed or interrupted turn
while its original terminal and conversation are still live. Close the tab
from the dashboard when you're done.

**For CI**, supply an APAS account token in `APAS_TOKEN` and specify
`--server wss://your-apas-host` if needed. From outside the checkout, pass
`--project <project-uuid>` to `run`. Add `--machine <machine-uuid>` when
several machines run that project. Without `--project`, APAS finds the nearest
`.apas` file in or above the current directory (or `-d DIR`) and targets this
machine by default. Other commands need only the task ID and the same account.
Pipe multiline input into `--prompt -` to keep it out of the caller's arguments.
Use a plain-text instruction of up to 16,000 UTF-8 bytes. Start with a word
so the prompt cannot be mistaken for an option or a provider command
(`-`, `/` and `!` are reserved at the start). The result limit is 256 KiB.

With `--json`, each command writes one object to
stdout. `run` and `resume` return as soon as APAS queues the request.
`status` reports the latest turn. `wait` pins the requested turn, or the first
one it sees. A new turn clears the previous `result`. The tab retains its
conversation history.

| `wait` exit | Meaning |
| --- | --- |
| 0 | `completed` with the provider's final text in `result` |
| 1 | `failed`, `stopped`, a changed turn, or a request error |
| 2 | Invalid arguments |
| 3 | `needs_input`. Answer the question in the tab and wait again |
| 124 | `timeout`. The turn can continue and you can wait again |

Use a timeout in CI. Login, trust dialogs and some provider prompts can require
attention in the dashboard. If delivery is uncertain, check `status` using
the returned task ID before submitting more work. Avoid typing another prompt
into the tab while a task is running.

These tabs use the project's shared checkout and the same permission bypass
as an interactive APAS terminal. Only submit trusted instructions. A completed
turn confirms the provider's reply. Check the changes and test results before
relying on them.

## Key concepts

### Panes

A pane hosts one agent. `PaneConfig.kind` decides how, and is independent of
`provider` (which binary) and `mode` (how autonomous).

New panes are **terminal panes** (`kind: "terminal"`). APAS allocates a pty,
execs the provider's real interactive TUI, and streams the raw bytes to xterm.js
in the browser. Nothing is parsed, so nothing has to keep pace with a provider's
output format.

`kind: "agent"` is the older structured path, where the CLI runs the provider
headlessly and parses its stream-JSON. It is kept only for panes that already
exist. Nothing creates one any more.

Claude, Codex, OpenCode, Antigravity, and OMP can host terminal panes. DeepSeek runs
the Claude binary against an Anthropic-compatible endpoint. APAS can install Antigravity or OMP when you open a tab on a host
that needs it. To install Antigravity separately, run
`scripts/install-antigravity.sh`. Sign in inside its terminal on first use.
For an existing custom installation, run
`apas config set antigravity_path /path/to/agy`. Pi was retired on 2026-11-13; see "Pi is retired; OMP remains" below.

Antigravity uses the raw terminal view. APAS does not import its conversation history.

### Terminal panes have history

An agent pane is observed directly, because the CLI parses its output. A
terminal pane has nothing structured to parse, so APAS reads the transcript each
provider already writes:

- **Claude** reports its own transcript through a `SessionStart` hook, so the
  pane is never guessing which conversation it is in.
- **Codex** is located by the terminal's process group, so several panes can
  share one directory without sharing history.
- **OpenCode** is asked for its session list and export.
- **OMP** is given a private session directory for each pane and is read back
  from the session file it writes there, so sibling panes and subagents
  sharing a working directory never mix.

That transcript is what gives a terminal pane its conversation view, its token
counts, and its working/idle state. Questions a Claude or OMP agent asks appear
there and can be answered there, and typed messages go straight into the live
pty. OpenCode has no question interface.

### More than one Codex login on a machine

> Released on the server and the web on 2026-12-29. A machine offers it only
> after its owner's next **Reboot to update** on the Machines page. Nobody has
> tried it with a real OpenAI account so far.

A machine has its own Codex login, called **Default**. It can keep further
**Codex logins** beside it, each with a name, and a new Codex tab can start on
any of them. Some of your tabs can then spend one ChatGPT account's Codex limit
and some another's, in the same project.

- **Add a login.** Only the machine's owner can. Use **Codex logins** on the
  Machines page, or **Add a login** under Codex in the `+` menu. The new login
  is signed out until someone signs in.
- **Sign in, also from a phone.** Press **Sign in** beside the login, on the
  Machines page or where you choose a login for a new tab. Read the notice, and
  press **I understand, get a code**. **Copy code and open page** opens
  OpenAI's page, where you enter the code with your own ChatGPT account. You
  can leave the APAS page meanwhile. If your browser drops the connection, open
  the login again: the code is still there until it expires, after 15 minutes
  at most. If ChatGPT says device codes are turned off, turn them on in its
  security settings. Only enter a code for a sign-in you started yourself.
- **Choose a login for a tab.** Pick Codex in the `+` menu, or in **Add agent**
  on a phone. If the machine has named logins, a **Codex login** step asks which
  one to use. The tab keeps that login. It never changes to Default by itself.
- **Sign out.** You can sign out a login you signed in to, and the machine's
  owner can sign out any. All its tabs stop, in every project. The same happens,
  within about half a minute, when someone runs Codex's `/logout` in one of
  them. To continue a tab, sign in again through APAS and reboot the tab's
  agent. APAS removes a login made with `codex login` after a sign-out. To be
  sure, also end the session in ChatGPT's security settings.

**Before you sign in on someone else's machine:**

- Your login is a file on that machine. Its owner, and any agent or person who
  can use a terminal tab there, can read and copy it. APAS cannot prevent that.
- Everyone who may run tabs on that machine can use your login and spend your
  Codex quota, without asking you. They also see your ChatGPT email and plan,
  your APAS email and how much of your limit is used.
- [OpenAI's terms](https://openai.com/policies/terms-of-use/) say you may not
  share your credentials or make your account available to anyone else. Letting
  others use your login may break them, and it is your account that is at risk.
  Agree on this with the machine's owner first.
- The APAS server passes on the code. It never receives the login itself.
- APAS signs your login out when you lose access to the machine. If the machine
  is offline then, that happens when it comes back. Ending the session at
  ChatGPT does not have to wait for it.

CLI tasks (`apas run`) always use the Default login. A machine whose home is on
NFS needs the directory described under "Pane hosts" before it can keep named
logins. `AGENTS.md` has the operator's side.

### Pi is retired; OMP remains

Raw Pi (`pi`) was retired as a provider on 2026-11-13. It can no longer be
created, switched to or launched, and `pi_path` is no longer a setting: a
config file that still has the key loads, and the key is dropped at the next
save. A request for a Pi tab is answered with "Pi is no longer supported. Use
OMP instead."

Old data still loads. A Pi tab saved in an `.apas` file stays listed and stays
stopped, shows that sentence above its read-only history, and can be closed.
A stored policy that lists `terminal:pi:official:default` loses that entry
when the server starts.

OMP (`omp`, <https://github.com/can1357/oh-my-pi>) is the Pi-derived agent APAS
hosts. It is a standalone binary with its own store under `~/.omp`. Install
and authenticate it on the host, override a nonstandard installation with
`apas config set omp_path /path/to/omp`, and allow
`terminal:omp:official:default` through cluster or project policy. The npm
package `oh-my-pi` is an extension for raw Pi and has nothing to do with an OMP
pane.

### Worktrees and diff review

A pane can be given its own git worktree and branch, under
`.apas-worktrees/pane-<id>/`, so it works in isolation. When it has one, a
**Diff** control appears in its header showing the unified diff against the
project's main branch, split into per-file sections and refreshed as the pane's
HEAD moves. From there you can **merge and close** the pane, or **discard** it
along with its branch. Closing a pane that owns a worktree offers the same
choice: leave the branch alone, merge it, or discard everything.

Diffs are computed from git, so they work for any pane with a worktree,
terminal panes included.

**Plan review** is the older per-pane policy that holds an agent's tool calls
until you approve them, set from the pane's role modal. It is built on the
structured event stream, so it applies only to legacy `agent` panes; a terminal
pane runs the provider's own permission prompts instead.

### Pane hosts

On Unix hosts, each terminal pane is owned by a hidden `apas pane-host` process
in its own tmux session, and the project CLI is only its authenticated
controller. This takes the provider's lifetime out of the CLI's hands: a
transport reconnect leaves everything running, and a CLI reboot re-adopts the
same live terminals afterward.

On Linux, APAS launches native Claude, Codex, and OMP terminal binaries from
private host-local copies under `/var/lib/apas/users/<uid>/providers/`. Pane
hosts use `/var/lib/apas/users/<uid>/pane-host/`. These persistent local paths
prevent an update to NFS-mounted home from unmapping a live process. Provision
each host once as an administrator:

```bash
sudo install -d -o root -g root -m 0755 /var/lib/apas /var/lib/apas/users
sudo install -d -o "$(id -u)" -g "$(id -g)" -m 0700 "/var/lib/apas/users/$(id -u)"
```

Until provisioned, APAS retains the existing host-local `/var/tmp` caches
instead of falling back to NFS. When provisioned, it migrates the verified
OMP release; old local copies remain available to running panes. Claude and
Codex keep their upstream installers; new panes pick up source changes.
Native OMP checks for updates in the background on new pane launches and
upgrades a local candidate with `omp update`; later launches use the verified
version. Script/package-manager launchers stay at their configured paths.
Network/update failures do not stop a pane from launching.

An explicit OMP agent **Reboot** instead performs a fresh update check and
waits for a verified executable before stopping the current provider. It
bypasses the background-check throttle and resumes the same pane conversation
on that exact executable. A preparation failure cancels the reboot and leaves
the running agent intact. Script/package installations still need their
package manager. **Reboot CLI** continues to preserve hosted provider processes;
use the agent's reboot control to replace OMP itself.

### Projects run inside one instance

A host runs one `apas` process per user, with the projects running inside it as
supervised tasks, plus one pane host per terminal pane. Stopping a project sets
a flag it observes rather than aborting it, and a project that panics unwinds
its own task without taking the others down.

### Clusters and administration

These are two separate jobs with two separate surfaces.

**Your virtual cluster** is `/machines`, available to every account with no role
check. It is derived, not stored: the machines your client registered, plus the
projects hosted in it. A project is hosted in your cluster once a placement
records it there: when your CLI registers or starts a project you own or
belong to, or when a member of your cluster creates one on a machine you
shared. So a project that someone else owns but that is placed in your cluster
is yours to administer. You can share that cluster with another account,
scoped to specific machines.

**System administration** is `/admin`. It is a credential, not an account: one
per deployment, stored outside the users table, with its own login. No UI can
grant it, and its token authorizes nothing else.

Belonging to a project is deliberately not the same as hosting it. Content
access is owner, member, or host; administration is host only.

## Configuration

### CLI config

`~/.config/apas/config.toml`:

```toml
[remote]
server = "wss://apas.mpaxos.com"
token = "your-token"

[local]
claude_path = "claude"
codex_path = "codex"
opencode_path = "opencode"
omp_path = "omp"
```

Set values with `apas config set KEY VALUE`. Useful keys include `server`,
`claude_path`, `codex_path`, `opencode_path`, `omp_path`, `deepseek_api_base_url`,
`deepseek_api_key`, `daemon_roots`, and the pane-host grace periods
`pane_host_adoption_grace_seconds` and `pane_host_reboot_grace_seconds`.

### Project file

Each project directory gets an `.apas` file holding its identity and its
restored panes:

```json
{
  "id": "uuid",
  "name": "project-name",
  "created_at": "2026-01-01T00:00:00Z",
  "disallowed_tab_types": [],
  "panes": [
    {
      "pane_id": 555,
      "label": "Claude 2",
      "kind": "terminal",
      "provider": "claude",
      "mode": "interactive"
    },
    {
      "pane_id": 920,
      "label": "Codex 2",
      "kind": "terminal",
      "provider": "codex",
      "mode": "interactive"
    }
  ]
}
```

A new project has **no panes**; you open what you want. A missing `kind` still
loads as `agent` so that files written before terminal panes existed keep
working.

`disallowed_tab_types` restricts which tab types users may create, where a tab
type is a pane kind plus a provider (`terminal:claude`, `terminal:codex`,
`terminal:opencode`, `terminal:antigravity`, `terminal:omp`). It is stored as a deny
list, so an empty value means everything is allowed and a provider added later
is permitted until an owner says otherwise. The CLI enforces it by re-reading
`.apas` on every request, because the web only hides menu entries.

`auto_approve_todos` and `auto_merge_prs` may still appear in older files. They
were read by the team loop and now do nothing.

## CLI reference

```bash
apas                     # Register the project in this directory, then exit
apas --attach            # Open the local terminal UI for a running project
apas --offline           # Run without a server
apas -d /path/to/dir     # Act on another directory
apas --headless          # Run one project without a TUI (debugging)

apas login               # Sign in to the server
apas whoami              # Show login status
apas logout              # Sign out

apas apps setup          # Install the optional local app builder
apas apps connect --help # Add model or GitHub credentials locally
apas apps disconnect ID  # Remove a saved connection
apas apps                # Run the foreground app host

apas config show         # Show configuration
apas config set KEY VAL  # Set a configuration value
apas update              # Check for updates and install
apas daemon              # Run the per-machine daemon
apas worktree            # Manage per-pane isolated git worktrees
```

## Architecture

```
┌─────────────────────┐    WebSocket     ┌─────────────────┐    WebSocket    ┌─────────────────────┐
│ CLI client          │ ◄───────────────►│ apas-server     │◄───────────────►│ Web frontend        │
│ (apas binary)       │                  │                 │                 │ (Next.js)           │
└─────────────────────┘                  └─────────────────┘                 └─────────────────────┘
        │                                         │
        │                                         ▼
        │                                ┌─────────────────┐
        │                                │ SQLite + JSONL  │
        │                                └─────────────────┘
        ▼
┌─────────────────────┐
│ Pane hosts (tmux)   │
│ Claude/Codex/…      │
│ pty + worktrees     │
└─────────────────────┘
```

- **APAS CLI** owns local panes, pane identity, isolated worktrees, and the
  `.apas` file, and supervises the pane hosts that hold the pty for each
  terminal pane.
- **APAS server** brokers project, session, and machine state between CLI and
  web clients, and keeps a bounded in-memory buffer of terminal output per pane.
  Terminal bytes are deliberately never persisted.
- **Web UI** provides the pane tabs, terminal and conversation views, diffs, the
  project overview, and the cluster and administration surfaces.

## Development

### Project structure

```
apas/
├── crates/
│   ├── client-cli/           # The apas binary
│   │   └── src/
│   │       ├── main.rs               # Entry point and config commands
│   │       ├── project.rs            # .apas project metadata
│   │       ├── pane_identity.rs      # Role/goal/backstory as a system prompt
│   │       ├── terminal_pane.rs      # pty host for terminal panes
│   │       ├── pane_host.rs          # Persistent per-pane host process
│   │       ├── claude_session_hook.rs# Which transcript a Claude pane writes
│   │       ├── worktree.rs           # Isolated worktree create/diff/cleanup
│   │       └── mode/dual_pane.rs     # Pane runtime: panes, deadloops, watchers
│   ├── server/               # Rust/Axum WebSocket + HTTP server
│   │   └── src/routes/               # ws_cli, ws_web, ws_daemon, auth, admin, cluster
│   └── shared/               # Wire types shared by CLI and server
├── packages/
│   ├── web/                  # Next.js web UI
│   ├── mobile/               # Mobile companion app
│   ├── protocol/             # Shared protocol definitions
│   └── terminal-web/         # Terminal rendering support
├── docs/                     # Design and operations notes
├── deploy/                   # nginx config and deployment assets
└── install.sh
```

### Building

```bash
cargo build                  # Everything
cargo build -p apas          # CLI only
cargo build -p apas-server   # Server only
```

### Running locally

```bash
# Terminal 1: server
RUST_LOG=info cargo run -p apas-server

# Terminal 2: web UI
cd packages/web && npm install && npm run dev

# Terminal 3: register a project
cargo run -p apas
```

### Tests

```bash
cargo test                                  # Rust
cd packages/web && npm test                 # Web
```

If Rust tests fail with `pool timed out while waiting for an open connection`,
the temp directory is out of space. The suite builds SQLite databases under
`TMPDIR`; point it somewhere with room:

```bash
TMPDIR=/var/tmp cargo test -p apas-server
```

## Further reading

**[AGENTS.md](AGENTS.md) is the canonical contributor and agent runbook**, with
the architecture, deployment procedure, and the reasoning behind decisions that
are easy to undo by accident. Read it before changing anything here.

- [docs/shared-clusters.md](docs/shared-clusters.md) — sharing compute: the
  trust boundary, role matrix, and rollout order
- [docs/cluster-administration.md](docs/cluster-administration.md) — cluster and
  deployment administration
- [docs/pane-work-summaries.md](docs/pane-work-summaries.md) — scope, privacy,
  retention, and rollback for pane work summaries
- [docs/one-instance-per-host.md](docs/one-instance-per-host.md) — why a host
  runs a single instance
- [docs/mobile-development-and-operations.md](docs/mobile-development-and-operations.md)
  and [docs/mobile-threat-model.md](docs/mobile-threat-model.md) — the mobile app

## License

MIT
