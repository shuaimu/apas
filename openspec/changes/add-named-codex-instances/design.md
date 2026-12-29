## Context

A Codex tab runs the real `codex` program on a machine, as the machine owner's OS user. Codex keeps its login, settings and conversations in one directory, its *Codex home*: `$CODEX_HOME`, or `~/.codex`. Every Codex tab uses that one directory today, so every person's tab spends the machine owner's login.

The word "instance" already has a meaning in APAS: a *project instance* is one machine's runtime of a project. This document says **Codex instance** or **login** and never "instance" alone where the two could be confused. Code uses `codex_instance`.

### What was checked, and how (2026-12-28)

| Fact | Checked by |
| --- | --- |
| The installed Codex is 0.179.0. `codex login` has `--device-auth` and `status` | `--version`, `--help` |
| A different `CODEX_HOME` is a separate login. An empty one is signed out | `codex login status` with an empty temporary home: "Not logged in", exit code 1 |
| The login is `auth.json` in the Codex home when `cli_auth_credentials_store` is `file` | [Codex authentication docs](https://learn.chatgpt.com/docs/auth) |
| `codex app-server` offers the device-code sign-in as structured messages: `account/login/start` with `{"type":"chatgptDeviceCode"}` answers `loginId`, `verificationUrl`, `userCode`; `account/login/completed` follows; `account/login/cancel`, `account/read`, `account/logout` exist. All are in the stable schema | `codex app-server generate-ts` |
| The installed Codex accepts that request over stdio and asks `auth.openai.com` for a code; `account/logout` answers; the process ends when its input closes | A private app-server with an empty temporary home and **no network**. The code request failed for lack of network, so no code was created |
| `account/read` gives the email and plan of a ChatGPT login | Generated types |
| A code lives 15 minutes, and the link is `https://auth.openai.com/codex/device` | Codex 0.160.0 source, `login/src/device_code_auth.rs` |
| `account/logout` also asks OpenAI to revoke the tokens. A failure to do so is only logged | Codex 0.160.0 source, `logout_with_revoke` |
| A token refresh never leaves a moment without `auth.json`. 0.179.0 writes `.auth-<random>` beside it and renames that over it. 0.160.0 empties the file and writes it in place. Only a logout removes it | The real 0.179.0 under `strace`, with an invented login, a stand-in for the token address and **no network**; 0.160.0 source, `login/src/auth/storage.rs` |
| `account/read` answers `"account": null` when nobody is signed in, and also when `auth.json` is empty, cut off or unreadable. With a model provider that needs no OpenAI login it says so together with `"requiresOpenaiAuth": false`. For a ChatGPT login it asks OpenAI first, and answers an error when it cannot | The same runs of 0.179.0 |
| `CODEX_ACCESS_TOKEN` in the environment overrides the stored login. An empty value counts as unset. The terminal UI ignores `CODEX_API_KEY` | Codex 0.160.0 source, `login/src/auth/manager.rs` |
| `daemon_auto_start = false` under `[features]` is accepted and reported as off | `codex features list` in a temporary home |
| Codex starts one background server per Codex home by default, which downloads its own copy of Codex into that home | Earlier APAS notes on 0.160 and 0.166, and the 0.160.0 source |

**Assumed, not checked:** that a full sign-in through `account/login/start` succeeds end to end (nobody signed in for this design); that 0.179 behaves as the 0.160 source where only the source was read; that a Codex running without its background server keeps its conversation file open, so the existing lookup finds it (the runbook records this for 0.157). Task 7.3 checks all three with a real login before any other person is invited.

### Where the code differs from the brief

- **Not everything assumes the default home.** `usage.rs` follows `CODEX_HOME`, but the conversation lookup always reads `~/.codex`. An owner who sets `CODEX_HOME` for the daemon already gets limits from one home and no history from the other. This change keeps the Default login exactly as it is and does not fix that.
- **The runtime check alone does not say which machine.** `check_session_runtime_access` ignores the machine when the project's owner hosts it. Asked about any machine of that owner, it answers yes to a project member. Decision 5 adds the missing test before a name or an email is shown.
- **Two current specs forbid part of this.** `shared-cluster-membership` denies members any "provider credential inspection or mutation", and `cluster-usage-reporting` denies them quota details. Both are amended.

## Goals / Non-Goals

**Goals:** several named logins on one machine; sign-in by the person, on their own device, without the login touching the server; plain words about who can read and spend it; the same flow on a phone; nothing changed for existing tabs.

**Non-Goals:**

- Isolation between instances. There is none; see Decision 4.
- A rule about who may start tabs or type on an instance beyond today's runtime access. The owner decided that use is shared.
- Moving a tab to another instance, or an instance to another machine.
- Named instances for `apas run`, tasks launched from the native app, the Codex work summarizer or autonomous workers. They stay on Default.
- Signing in with an API key or an access token from the web. Either would pass through the server.
- The same for Claude, OMP or other providers.

## Decisions

### 1. An instance is its own Codex home on the machine's local disk

```
<root>/                     0700
  instances.json            0600   the list: id, name, created_at, signed_in_by,
                                   signed_in_at, account {email, plan},
                                   sign_in (a random text per login),
                                   login_file (inode, size and times of auth.json),
                                   closing (an accepted sign-out or delete),
                                   signed_out (no sign-in through APAS since the
                                   last sign-out through it),
                                   signed_out_accounts (hashes, not emails)
  instances.lock            0600   held while the list changes
  <id>/                     0700   12 lowercase hex characters, random
    home/                   0700   CODEX_HOME: config.toml, auth.json, sessions/ ...
    sqlite/                 0700   CODEX_SQLITE_HOME
    usage.json              0600   the last usage limits
  <id>                      0600   an empty file, where a deleted instance was
```

`<root>` is the first of these that qualifies:

1. `/var/lib/apas/users/<uid>/codex`, when `host_storage::durable_user_root()` accepts that machine's directory.
2. `<CLI config directory>/codex`, when that directory is on a local disk. The test is the one `app_host.rs` has: not NFS, CIFS or SMB. This covers a laptop and a Mac.
3. Otherwise instances are unavailable, with the reason: "`<host>` has no private local storage for Codex instances. Create /var/lib/apas/users/`<uid>` on it as the APAS runbook describes."

It is never the shared home and never `/var/tmp`, which the system cleans after 30 days.

**A root that has a list stays the machine's root.** Otherwise a machine that is provisioned later would start an empty list in the first place, and the logins in the second would be out of everybody's sight, on the disk and beyond a sign-out. An empty list gives way to one with instances. If both have some, the first is used, the other is named in the log, and nothing is moved. If the first has a list and is not in order at the moment, instances are unavailable until it is.

**A list that cannot be read is never written.** Instances are then unavailable, and a tab says so instead of claiming that its login is gone: "This tab's Codex instance cannot be used now, because the list of instances on this machine cannot be read. Once it can be read again, reboot this tab's agent."

- **Two machines that share a home share no instance.** Each has its own list and its own logins. This also avoids two machines refreshing one login's tokens. The shared `.apas` holds only an opaque id, on a tab that is tagged with its machine.
- The root is made canonical before use, because Codex reports canonical paths and the lookup compares them. Every directory is checked like `ensure_private_codex_sqlite_home` does: owned by this user, not a symlink, mode 0700. An id is checked against `^[0-9a-f]{12}$` before it is joined to a path.
- The daemon is the only writer of the list. It writes a temporary file and renames it.
- APAS writes `home/config.toml` once, when the instance is added:

  ```toml
  cli_auth_credentials_store = "file"

  [features]
  daemon_auto_start = false
  ```

  The first line keeps the login in this directory, where sign-out can remove it, and not in the owner's keyring. The second stops Codex from leaving a background server behind that still holds the login after a sign-out, and from downloading another Codex per instance. The pane host already keeps a tab alive, so nothing is lost.
- **The owner's `~/.codex` settings are not copied.** They can hold keys for tools and a different model provider. A new instance starts with Codex's own defaults, so its model or tools can differ from a Default tab. Anyone with a tab on it can edit its `config.toml`.
- These directories hold logins. A backup of `/var/lib/apas` copies them too.

*Not chosen:* several logins inside one Codex home (`accountSession/*`). It exists only in Codex's experimental schema, and one switch would change every running tab.

### 2. A tab records an opaque id, and nothing else

`PaneConfig` gains `codex_instance: Option<String>`. Absent means Default, which is every existing tab. The id reaches everyone who may read the project; **the name and the account never travel with a tab**. They come in a separate frame (Decision 6) that only people with access to the machine receive. Default tab labels stay "Codex N", and no status text or log line contains a name or an email.

- The id is fixed for the tab's life. Conversations live in the instance's home, so another instance could not resume them. Rebooting a tab's agent keeps it. Switching the tab to another provider clears it, and switching back gives Default.
- **A tab never falls back to Default.** If its instance is signed out, or not on this machine, the tab does not start and says so. Falling back would spend the owner's login without anyone choosing that.
- `AddPane` gains the same optional field. The server accepts it only for a Codex terminal tab, on a machine and CLI with the capability, for an instance that machine reports as signed in. The CLI checks again.
- The launch profile stays `terminal:codex:official:default`. No policy, tab type or allowlist changes.

For a tab with an instance, the environment is:

| Variable | Value |
| --- | --- |
| `CODEX_HOME` | `<root>/<id>/home` |
| `CODEX_SQLITE_HOME` | `<root>/<id>/sqlite` |
| `CODEX_ACCESS_TOKEN`, `CODEX_API_KEY` | empty, so a value in the daemon's environment cannot replace the login |

`OPENAI_API_KEY` is left alone: Codex's login does not read it, and a project's own tests may need it. A `codex` that an agent runs inside the tab inherits the home and spends the same login.

### 3. Every place that assumes one Codex home

A new type `transcript::CodexHome` holds the path of a Codex home. `CodexHome::default_login()` is `~/.codex`, exactly as today. The functions below take it in place of the user's home directory.

| Place | Today | Must do |
| --- | --- | --- |
| `mode/dual_pane.rs` `build_pane_env_overrides` | Sets `CODEX_SQLITE_HOME` to `/var/tmp/apas-codex-sqlite-<uid>` | Default: unchanged. Instance: the table above |
| `terminal_pane.rs` `terminal_args_for` | Looks in `~/.codex` for the conversation, to choose `codex resume <id>` or the picker | Take the home from the tab's `CODEX_HOME` in the `env` it is launched with. This also covers the pane host, with no change to its protocol |
| `transcript.rs` `codex_rollout_paths`, `codex_user_session_exists`, `find_codex_rollout`, `find_codex_rollout_for_process_group`, `find_codex_rollout_in_proc` | `<user home>/.codex/sessions` | `<codex home>/sessions` |
| `transcript/codex_daemon.rs` `find_rollouts` | One control socket under `~/.codex` | The tab's home. Keep the client name and the empty capabilities. With the background server off there is normally no socket, and that is not an error |
| `mode/dual_pane.rs` transcript watcher (from line 4014) | One lookup under the user's home for all Codex tabs | Group Codex tabs by home and look up each group in its own home. A failure in one home must not hide another's tabs. The time limit covers all groups together |
| `mode/dual_pane/pane_tasks.rs` `verify_codex_source` (line 420) | The user's home, to confirm which conversation an `apas run` task owns | `CodexHome::default_login()`. Tasks always use Default |
| `mode/dual_pane.rs` lines 12812 and 13670, headless agent panes from before terminal tabs | The Default environment | Unchanged. They can never carry an instance |
| `usage.rs` | One login file, one `codex` slot in a cache on the shared home | Default: unchanged. Instance: read `<home>/auth.json`, ignore the `CODEX_*` overrides, cache in `<id>/usage.json` |
| `mode/dual_pane.rs` `active_usage_providers` | Any Codex tab makes the project report the Default limits | Only a Codex tab without an instance counts |
| `summary_runner.rs`, Codex adapter | Default login | Unchanged. A summary of an instance's tab is made with the Default login |
| `packages/web/src/lib/usageLimitStatus.ts` | A Codex tab gets the machine's Codex limits | A tab with an instance gets that instance's limits, or none |

### 4. There is no isolation, and APAS says so

Every tab on a machine runs as the owner's OS user with permission prompts off. So:

- the machine's owner can read, copy and use every login stored there;
- so can every agent in every tab there, and therefore everyone who may type into one;
- file permissions, a keyring or encryption with a key on the same machine do not change that. They keep out *other OS users* only;
- APAS's rules about who may sign out, rename or delete govern the APAS controls. Someone in a tab can run `/logout`, or sign in as someone else, without them.

The sign-in screen says this before the sign-in (Decision 8).

**What would really improve it**, none of it in this change:

1. *The person's own machine.* A tab that runs on a machine the person owns keeps their login there. Projects can already run on several machines. The gap is that only a project's owner can join a second machine from the web.
2. *A separate OS user per instance.* Tabs of different instances could not read each other's files. It needs an administrator on each machine, a privileged launcher, and shared write access to the checkout. The machine's administrator could still read everything.
3. *A gateway that holds the login*, with tabs in containers that never see it, as the autonomous-worker design has. Others could still spend the quota but could not copy the login. It also needs 2 or its equivalent, and OpenAI would have to allow a ChatGPT login to be used that way.

### 5. Who may do what

One server module, `crates/server/src/codex_instances.rs`, answers every question. First, how the person reaches the machine:

```rust
enum CodexAccess { None, User, MachineOwner }

/// MachineOwner: the machine's daemon is registered under this account.
/// User: an active member of that account's cluster who may use this machine;
///   or, with a session: that account hosts the session, this machine runs or
///   lists the session's project, and check_session_runtime_access is true
///   for this machine.
/// None: anything else, and any database error.
async fn codex_access(state, user_id, machine_id, session_id: Option<Uuid>) -> CodexAccess
```

| Action | Who | Function |
| --- | --- | --- |
| See names, states, accounts, limits | `User`, `MachineOwner` | `may_see` |
| Start a tab, type into one | Today's runtime checks, nothing more | unchanged |
| Add | `MachineOwner` | `may_add` |
| Rename, delete | `MachineOwner` | `may_manage` |
| Sign in to a signed-out one | `User`, `MachineOwner` | `may_sign_in` |
| Cancel a sign-in under way | who started it, `MachineOwner` | `may_cancel` |
| Sign out | who signed in (while they still have access), `MachineOwner` | `may_sign_out` |

**`may_add` is one line**: `access == MachineOwner`. To let everyone add, change it to `access != None`. The web shows the control from `can_add`, which the server sends, so nothing else changes.

**Why sign-out is limited to two people.** The person who signed in must always be able to take their login back. The machine's owner answers for what is stored there. Anyone else could end other people's running tabs. To *replace* a login, sign it out and sign in again. There is no separate action, so a login is never replaced under a running tab.

A login that appeared without APAS (someone signed in inside a tab) has no known person. Only the machine owner can sign that one out.

The same functions fill the permission flags that viewers receive and decide each request. A hidden button is never the check. A request about a machine the person has no access to, or that does not exist, gets one answer: "You cannot use Codex instances on this machine."

### 6. The messages

Capability: `codex_instances_v1`, in the new `crates/shared/src/codex_instances.rs`. Three peers negotiate it separately:

- **Daemon:** advertises it in `daemon_capabilities`, and only in `ClaimMode::Instances`, because a configured machine id does not identify one machine. It sends the new frames only when the server echoes it.
- **CLI (a project's runtime):** advertises it in `cli_capabilities`. The server sends an `AddPane` with an instance only to such a CLI. An older one would ignore the field and use the owner's login.
- **Viewer:** lists it in `Authenticate`. Only such a connection gets the new frames. Older native builds drop their connection on an unknown frame.

```rust
pub const CODEX_INSTANCES_CAPABILITY: &str = "codex_instances_v1";
pub const CODEX_INSTANCES_MAX: usize = 20;                    // per machine
pub const CODEX_INSTANCE_NAME_MAX_CHARS: usize = 40;
pub const CODEX_SIGN_IN_NOTICE_VERSION: u32 = 1;
pub const CODEX_VERIFICATION_URL_PREFIX: &str = "https://auth.openai.com/";

pub fn is_codex_instance_id(id: &str) -> bool;                // ^[0-9a-f]{12}$
/// Trims; 1 to 40 characters, no control characters, not "Default" in any case.
pub fn normalize_codex_instance_name(name: &str) -> Result<String, String>;

#[serde(tag = "type", rename_all = "snake_case")]
pub enum CodexInstanceAction {
    Add { name: String },
    Rename { instance_id: String, name: String },
    Delete { instance_id: String },
    /// `notice` is the version of the sign-in notice the person was shown.
    SignIn { instance_id: String, notice: u32 },
    CancelSignIn { instance_id: String },
    SignOut { instance_id: String },
}

/// Server to daemon. `requested_by` is the authenticated account, or None when
/// the server signs a login out because its person lost access.
pub struct CodexInstanceCommand { request_id: String, requested_by: Option<Uuid>, action: CodexInstanceAction }

#[serde(rename_all = "snake_case")]
pub enum CodexSignInState { SignedOut, SignedIn, #[serde(other)] Unknown }
pub struct CodexAccountLabel { email: Option<String>, plan: Option<String> }

/// Daemon to server: everything, each time.
pub struct CodexMachineReport { unavailable_reason: Option<String>, instances: Vec<CodexInstanceReport> }
pub struct CodexInstanceReport {
    instance_id: String, name: String, state: CodexSignInState,
    signed_in_by: Option<Uuid>, signed_in_at: Option<String>,
    account: Option<CodexAccountLabel>,
    pending: Option<CodexPendingSignIn>, failure: Option<CodexSignInFailure>,
    limits: Option<UsageLimits>, running_tabs: u32,
}
pub struct CodexPendingSignIn { requested_by: Uuid, code: Option<CodexDeviceCode> }  // None until Codex answers
pub struct CodexDeviceCode { verification_url: String, user_code: String, expires_at: String }
pub struct CodexSignInFailure { requested_by: Uuid, message: String }

/// Server to viewer: one machine, as this person may see it.
pub struct CodexInstancesView {
    accessible: bool, online: bool, supported: bool, is_owner: bool, owner_email: Option<String>,
    unavailable_reason: Option<String>, can_add: bool, instances: Vec<CodexInstanceView>,
}
pub struct CodexInstanceView {
    instance_id: String, name: String, state: CodexSignInState,
    signed_in_by_email: Option<String>, signed_in_by_me: bool, signed_in_at: Option<String>,
    account: Option<CodexAccountLabel>, limits: Option<UsageLimits>, running_tabs: u32,
    signing_in: Option<CodexSigningIn>, failure: Option<String>,
    can_sign_in: bool, can_cancel: bool, can_sign_out: bool, can_rename: bool, can_delete: bool,
}
/// `code` is filled only for the person who started this sign-in.
pub struct CodexSigningIn { mine: bool, code: Option<CodexDeviceCode> }
```

| Enum | New variant or field |
| --- | --- |
| `DaemonToServer` | `CodexInstances { report: Box<CodexMachineReport> }` |
| `DaemonToServer` | `CodexInstanceReceipt { request_id, accepted: bool, reason: Option<String>, instance_id: Option<String> }` |
| `ServerToDaemon` | `CodexInstance { command: Box<CodexInstanceCommand> }` |
| `WebToServer` | `ChangeCodexInstance { machine_id: Uuid, session_id: Option<Uuid>, request_id: String, action: CodexInstanceAction }` |
| `WebToServer::AddPane` | `codex_instance: Option<String>` |
| `ServerToWeb` | `CodexInstances { machine_id: Uuid, view: Box<CodexInstancesView> }` |
| `ServerToWeb` | `CodexInstanceReceipt { machine_id, request_id, accepted: bool, reason: Option<String>, instance_id: Option<String> }` |
| `PaneConfig` | `codex_instance: Option<String>`, omitted when absent |

Optional fields use `#[serde(default, skip_serializing_if = "Option::is_none")]`. Lists parse leniently: an entry that does not parse is dropped, not the frame. The large payloads are boxed, because inline ones once overflowed the server's stack. `ServerToCli` gains no variant, so `scope()` does not change. `CodexDeviceCode` gets a hand-written `Debug` that prints `[redacted]`.

**The daemon is the source of truth.** It reports after each registration and after each change. An accepted change is in a report before its answer goes out, on the same connection and without waiting for the limit of one report a second. The server decides the next change by the last report, and the web signs in to a new login at once. The server keeps the last report per machine in memory only. After a server restart the list is unknown until the machine registers, and the web then offers plain Codex as today.

**Who gets the view.** A capable connection gets a machine's view after it signs in, for each machine its account owns or may use as a member; after it attaches a session, for each machine that runs or lists that project; and after each change, for as long as `codex_access` holds. When access ends it gets `accessible: false` with an empty list, and the web drops what it had. A machine that goes offline keeps its last list with `online: false`, and every change is refused.

**A request is answered once and never sent again.** The daemon answers when it has checked the request and started, not when a sign-out has finished; the outcome arrives as a new report. The server answers for it after 20 seconds, or at once when the machine disconnects: "`<host>` did not confirm the change. Check the list before trying again." Names are checked on both sides. The daemon decides about duplicates, under its lock.

### 7. Sign-in, sign-out and delete on the machine

**Sign-in.** On `SignIn`, for a signed-out instance with no sign-in under way, the daemon:

1. starts `codex app-server` with stdio, the instance's environment, and its own process group. The program is the one a Codex tab would run there;
2. sends `initialize` (client name `apas`, which only labels this private process) and `initialized`, then `account/login/start` with `chatgptDeviceCode`. It allows 60 seconds, because a loaded machine took 19;
3. accepts the answer only if the link starts with `https://auth.openai.com/`, and reports it with an expiry 15 minutes ahead;
4. waits for `account/login/completed`. On success it calls `account/read`, records the account label, the person and the time, fetches the limits once, and reports. Otherwise it reports the failure, for that person only;
5. closes the process's input. After 5 seconds it ends the process group.

The code lives in memory only. It is never in a file or a log. A daemon that restarts forgets a sign-in under way, and the person starts again. If Codex does not know the method: "Codex on `<host>` is too old to sign in from APAS. Update Codex there."

Structured messages were chosen over reading the text of `codex login --device-auth`, which is written for people and can change with any release.

**The state is "a login is stored".** The daemon checks every 5 seconds whether `auth.json` exists. It does not open it for this. If one appears that APAS did not create, the person is unknown and the label is read again. After a sign-out that is different: see "A sign-out is final".

**A login that disappears is a sign-out**, like one through APAS: every tab on the instance ends with the signed-out status, and it is final. Codex's own `/logout` in one tab does that. The other tabs still have the login in memory. They could go on using it after its person lost access, and store it again as a login of nobody known. **The price: a `/logout` in one tab ends all other tabs on that instance, in every project, also other people's.** APAS says nothing before, because it does not see it coming.

A moment without a file ends nothing. The daemon signs out only when all of this holds:

1. `auth.json` does not exist, in three checks in a row, which is 10 seconds. An empty or unreadable file is a file: a refresh on a full disk leaves an empty one, and the tabs go on. A directory that is open to others, unreadable, a link or missing, as when its disk is not mounted, says nothing about the login.
2. A private Codex then answers that nobody is signed in, and that it needs an OpenAI login. A Codex that does not start, does not answer, or answers anything else proves nothing. It is asked again as in "No answer is not another login".
3. The file is still missing after that answer.

Until then the state is `Unknown`, and the report still names the person, so that the login ends with their access. No tab starts, no sign-in starts, and running tabs go on. If the file is there again, nothing has changed. The next daemon starts from the first step. A sign-out that a person or the server asks for in that time needs no proof. The daemon answers "already signed out" only when no tab may still have the login. None of this applies to Default, to an instance that never had a login, or while a sign-in is under way.

**A login can be replaced in its place**, by `codex login` inside a tab. The first person's name must not stay on it: losing access would sign the second person out. The daemon sees that the file is another one from its inode, size and times, without opening it. Codex itself also writes it again, whenever it refreshes the tokens, so the daemon then asks a private Codex whose login it is. The same email is the same login: the person and `sign_in` stay. Another email, or another kind of login such as an API key, makes the person unknown and gives the login a new `sign_in`. Two logins of one email in different workspaces look the same.

**No answer is not another login.** Codex may be in the middle of an update, too old for the question, hang, or see no login. Then nothing changes: the person, the label and `sign_in` stay, the person can sign out and loses the login with their access, and running tabs stay healthy. The question stays open, also for the next daemon, because `login_file` in the list is still the earlier file. Codex is asked again after 5, 10, 20, 40 and then every 60 seconds, and at the next check when it answered for another instance of the machine. The price: if it was in fact another person's login, it is shown with the first person's name until Codex answers, the limits may already be its own, and it ends when the first person signs out or loses access. Once Codex works again that lasts about a minute at most, plus the time Codex takes to answer. If Codex never named the account of a login, its first answer is taken as that login's account, also if the file changed meanwhile, because there is nothing to compare it with.

A login that OpenAI has expired still reads as signed in; Codex says so in the tab, and signing out and in again fixes it.

**A directory that somebody opened to others**, such as with `chmod 755` in a tab, is not used: its state is `Unknown` and no tab starts. The report still names the person who signed in, so that the login ends with their access. A sign-out makes the directories private again and removes the login. It runs no Codex there if others could write to them, because Codex does what a configuration in its home says. If a directory is a link, or belongs to somebody else, nothing in it is touched, and only a delete is possible. If only `auth.json` is a link, the link is removed.

**Sign-out**, in this order, so that no running Codex can write the login back:

1. No new tab starts on this instance. The daemon notes the request as `closing` in the list, and only then answers "accepted". From then on every process that reads the list refuses the instance.
2. Its running tabs on this machine end, in every project, with the status "This tab's Codex instance is signed out. Sign in to it, then reboot this tab's agent." The daemon waits up to 15 seconds. Then it ends the pane hosts on the instance that no project has taken over, and waits up to 30 seconds for its own private Codex.
3. If someone turned the background server on in this home, `codex app-server daemon stop` ends it.
4. `account/logout` runs in a private app-server.
5. If `auth.json` still exists, the daemon deletes it without reading it. If that fails, the instance stays signed in and the reason is shown.
6. A process that this did not see end can still write the login back. While there may be one, no tab and no sign-in starts, and whatever appears is removed: until the tabs that outlived step 2 have ended, and for 10 seconds after a pane host or a private Codex was ended from outside. Then `closing` is cleared.

**A sign-out is final**, through APAS or by a login that disappeared. A Codex that ignores the signals to end, and lost its daemon in a crash, can store the login again for as long as it runs. The next daemon does not know its process, and APAS signals nothing that it cannot prove to be its own. So after a sign-out, an `auth.json` that appears without a sign-in through APAS is not a login. `signed_out` in the list says so, also to the next daemon. No tab starts on it, it is never shown as signed in, and each 5-second check removes it again. If it cannot be removed, the state is `Unknown`. Only the next completed sign-in through APAS ends this. The price: whoever runs `codex login` by hand with this `CODEX_HOME` after a sign-out in APAS or a `/logout` in a tab finds that login removed, and has to sign in through APAS. An instance that was never signed out, or was signed in through APAS since, keeps the rule above for a login that appears by itself.

**A sign-in after a sign-out checks that the new login is the one that stays**, because such a Codex can still write:

- *Before the new login is stored:* what it wrote is replaced. The file is removed before the sign-in starts, and no tab starts meanwhile.
- *Between the new login and the end of the sign-in:* the Codex that signed in says from its memory whose login it got, and a second one, which reads the file, whose is there. The sign-in counts only if both name the same account. Otherwise the file is removed, and the person is told that the earlier login was stored over theirs and to sign in again.
- *Later:* the file is another one than the one that was confirmed, so Codex is asked. If it names an account that was signed out here before, that is no new login but the earlier one: the instance is signed out again, its tabs end, and the person gets the same text. The list keeps a hash of each such account for this, and drops it when that account signs in here again.

If one of the two does not answer, the sign-in succeeds and the question stays open as above; another account in the answer is then the earlier login. If the earlier login is of the same account, the two cannot be told apart. The same is true if it is written in the few milliseconds between Codex storing the new login and reading it back.

**It is finished also if the daemon ends on the way.** The next one finds `closing` and starts again from step 1. Every step can be repeated. The 10 seconds of step 6 then always pass, because a Codex that the last daemon was ending may still run without a pane host that says so. If the list cannot be written, as on a full disk, the sign-out goes on without the note: an instance whose login cannot be removed because of that would be worse. The list is then written as soon as it can be.

The tabs and their history stay. After a new sign-in, rebooting a tab's agent resumes its conversation, **now with the new person's login**. APAS cannot see whether OpenAI revoked the old tokens, so the confirmation tells the person where to end the session at OpenAI.

**Delete** does the same, then renames `<id>` to `.deleting-<id>`, puts an empty file in its place, removes the directory, and drops the instance from the list. The empty file stays: a Codex that still runs would otherwise make the directory again and store its login there, where nobody looks any more. Without that file in place the instance stays on the list. Once the directory is gone the instance is deleted, also if the list cannot be written: that is tried again at every check and at the next daemon start. Leftovers are removed at the next daemon start. Codex's own conversation files go with it; the history in APAS stays. Its tabs stay as stopped tabs that can only be closed: "This tab's Codex instance no longer exists on this machine. Close this tab and open a new one."

**How the daemon ends tabs.** Projects run inside the daemon, so this is one in-process module that both sides use:

```rust
// crates/client-cli/src/codex_instances/mod.rs
pub struct TabLease;                                  // held while a tab's process lives; dropping it counts the tab out
pub enum InstanceEvent { Ended { instance_id: String, status: &'static str } }
pub fn begin_launch(instance_id: &str, project_id: Uuid, pane_id: u32) -> Result<(CodexInstancePaths, TabLease), String>;
pub fn paths(instance_id: &str) -> Option<CodexInstancePaths>;       // { home, sqlite }, for lookups
pub fn is_usable(instance_id: &str) -> bool;                         // known here and signed in
pub fn subscribe() -> tokio::sync::broadcast::Receiver<InstanceEvent>;
```

`begin_launch` fails with one of the two texts above, or with the one for a list that cannot be read. Each project's runtime subscribes, ends the matching terminals, and records the status through `launch_status`, so that it survives a reconnect. At project start, a tab whose instance is not usable is left out of the pane hosts to keep, as a retired tab is, so its old process is not adopted.

A tab adopts a pane host only if the host was started on the same instance under the same sign-in (`TabLease::sign_in`). Any other host of the tab is ended, and the conversation is resumed in a new process. Without the second half, a host that survived a daemon crash would become B's tab with A's login, if A signed out and B signed in before the project started. The host's tmux session name holds the instance's id and a digest of the sign-in. It is not a field of `runtime.json`, because the host rewrites that file whenever it is adopted, and a host that runs an older `apas` drops fields it does not know. The name survives. A host on Default has the name it always had.

**A daemon started inside an instance's tab** would have that login as its Default: a tab's environment has `CODEX_HOME` and `CODEX_SQLITE_HOME`, and empty tokens. So `apas` drops them when it starts, whatever its subcommand is, if they lead to an instance's directory. A pane host gets its environment from the project's tmux server, which can be older than the daemon; it is an `apas` too and does the same. A `CODEX_HOME` elsewhere is the owner's choice and stays.

### 8. What people see

**Choosing a login.** After Codex is chosen, the `+` menu and the phone's Add agent sheet show **Codex login** when the target machine is online, supports this, and has a named instance. Without one, choosing Codex creates the tab at once, as today.

- "Default", with "`<owner's>` login on `<host>`".
- Each instance: its name, then "Signed in by you", "Signed in by `<email>`", or "Signed out". A signed-in one also shows how much of its limit is used.
- A signed-out one cannot be chosen and offers **Sign in**. After the sign-in it is selected.
- **Add a login** when `can_add` is true.
- Preselected: the one last used on this machine in this browser, else the only one signed in by this person, else Default. Only ids are stored in the browser, under `apas_codex_instance:<user>:<machine>`.

When there is no named instance yet and `can_add` is true, the Codex entry gets a second line, **Add a login**, so the first one can be added on a phone too.

**Before a sign-in**, on a screen of its own:

> **Sign in to Codex on `<host>`**
>
> You will sign in to "`<name>`" with your own ChatGPT account. Read this first.
>
> - Your login is stored in a file on `<host>`. `<owner>` owns that machine. `<owner>`, and any agent running there, can read and copy it.
> - Everyone who may run tabs on `<host>` can use this login and spend your Codex quota. APAS does not ask you each time.
> - They also see your ChatGPT email and plan, your APAS email, and how much of your limit is used.
> - OpenAI's terms say you may not share your credentials or make your account available to anyone else. Letting others use this login may break them. [Read OpenAI's terms]
> - The APAS server passes on the sign-in code. It never receives the login itself.
> - You or `<owner>` can sign it out here. APAS signs it out if you lose access to `<host>`.
>
> [Cancel] [I understand, get a code]

The machine's owner sees "You own that machine" in the first line and no `<owner>`. The request carries the version of this notice. The server refuses another version: "Reload the page to read the current sign-in notice." So an old page cannot skip a changed notice. Change the text and the version together.

**The code:** "1. Open OpenAI's sign-in page." with **Copy code and open page**; "2. Enter this code." with the code in large type and **Copy code**; "The code works until `<time>`. You can leave this page. The sign-in continues on `<host>`." Below: "Only continue if you started this yourself." and "If ChatGPT says device codes are turned off, turn them on in ChatGPT's security settings, or ask your workspace's administrator, then get a new code."

On a phone the browser often drops its connection while the person is on OpenAI's page. The code belongs to the *person*, not to the connection, so it is there again when they come back, or the instance reads "Signed in by you".

**Managing.** The Machines page gets a **Codex logins** section with one block per machine and Add, Rename, Sign in, Sign out and Delete, each shown from the flags. The picker opens the same panel for that machine, because a person with only a project share does not see that machine on the Machines page. It is a dialog on the desktop and a sheet on a phone, chosen with `useMobileLayout`. Sign out and Delete ask first and name the number of running tabs: "Sign out `<name>`? N tabs on `<host>` stop. To be sure, also end the session in ChatGPT's security settings."

**On a tab.** Its toolbar shows the instance's name to people who have the view. A tab stopped for a sign-out shows its reason and, when `can_sign_in` is true, **Sign in**.

### 9. What the APAS server sees, and what it does not

| It sees | It does not see |
| --- | --- |
| Instance names, states, the APAS account that signed in, the number of running tabs. In memory | `auth.json`, access or refresh tokens |
| The ChatGPT email and plan, and the usage limits. In memory | The secret half of the device-code exchange. Codex keeps it on the machine |
| OpenAI's link and the one-time code while a sign-in is under way. In memory, sent to that person only | The person's ChatGPT password or second factor. They are typed on OpenAI's page |
| The terminal bytes of every tab, as today. They are kept in memory and can contain what Codex prints, such as the email in `/status` | |

A one-time code lets nobody sign in as the person. But whoever can show a person a code from *their own* sign-in receives that person's login. Any account can run a changed daemon and add anyone to its cluster by email, so **the server believes nothing a daemon says about people by itself**:

- A sign-in is shown as a person's own, with its code, only when this server passed on that person's request for that instance and the daemon did not refuse it, for at most 20 minutes. Any other sign-in is shown as somebody else's, without its code, and the server asks the machine to cancel it.
- A login is a person's when it completes such a request. In the first list of instances after a server start it is also theirs if they have access to the machine now. Otherwise nobody is named as its person: no email and no audit row. If they have no access, the server still asks for the sign-out.
- A failure text is shown to a person only for a request of their own.

**Whom the server knows does not depend on the last report.** It is kept while a machine reports that it cannot use its instances, has none, leaves one out, or names somebody else, as an older list does that was restored. When the machine names the same person again, the login is theirs again. It ends when the instance is reported signed out, or is gone after a delete. A report with a reason why instances cannot be used is shown, and changes nothing else. Neither it nor an empty list is the first list, because a daemon that started before its storage was in order sends one of them. That gives a changed daemon nothing it did not have: it could as well have sent nothing until then. Once there was a first list, there is no second one, also not after a new registration or an older version. Only the list of another account that registers the same machine starts over, as a new machine would.

One case stays open. The server restarts, the daemon's first list is another one than usual, with instances but not all, and the rest appears later. Nobody is named for a login in that rest until its person signs in again or the server restarts. The machine's owner can sign it out, and it still ends with its person's access. The server cannot tell this from a daemon that makes up a login.

A server restart forgets the requests. A sign-in under way is then cancelled, and the person starts again. It can complete before the machine hears of the cancel. If the first list had it under way, for a person with access, the login is then theirs, as it would have been a moment earlier. Its code is not shown and no completed sign-in is recorded, because the server did not see it asked for. What remains is a person who starts a sign-in on a machine themselves: that machine can show them any code, and it will hold their login anyway. The same is true of the server.

**Text from a daemon is bounded** when a report is accepted: names at 40 characters, reasons and failures at 500, account labels and limit texts at 254. A code is not shown at all if its link is not OpenAI's or is longer than 200 characters, if it has more than 32 characters, or if its expiry is not a time.

**Logs:** no log line contains a frame of this family, a name, an email, a code or a link; ids only. The WebSocket library writes whole messages at trace level, so the server and the CLI cap it at info whatever `RUST_LOG` says. **Audit:** one row for each accepted add, rename, delete, sign-in start, completed sign-in, sign-out and automatic sign-out, with target type `cluster`, the machine owner as target, and `machine_id`, `instance_id` and for a sign-in the notice version. No name and no email, because the system administrator reads audit rows and may have no access to the machine.

### 10. When access ends, and other changes underneath

| What happens | Result |
| --- | --- |
| A project share or a cluster membership ends, or loses this machine | The person's view of the machine is cleared at once. Their tab requests are refused as today. If one of the logins is theirs, APAS signs it out, and their sign-in under way is cancelled |
| Their account is suspended | The same. APAS does not delete accounts |
| The project that gives them access is suspended | The same, unless they have another route to the machine |
| The machine is offline then | Signed out when it next registers, from its first report |
| The machine goes offline | The list stays, marked offline. Changes are refused: "`<host>` is offline. Nothing was changed." |
| The machine's owner is suspended | Their daemon can no longer register, so no one can use it through APAS. The logins stay on its disk. A person ends theirs at OpenAI |
| An instance is deleted while tabs run | Decision 7 |
| The project is closed | Its tabs stop. Instances are not affected |
| The machine changes APAS account | The list stays with the machine. The access of each person who signed in is checked against the new owner at its registration |

**Why sign out automatically.** Without it, the person loses the controls at the moment their quota becomes available to people they no longer work with.

The test for it matches the notice: a login ends when the person has no route left to *that machine*. They keep it while they own the machine, are an active member who may use it, or have a role in an active project of the machine's owner that is on this machine. A project on another machine of the same owner does not count, and neither does a suspended one, because nobody reaches a machine through it.

A project is on the machine, whether it runs or not, when one of these holds:

- the machine's daemon lists it. A daemon lists every project registered there, also stopped ones, and the server keeps the last list while the machine is offline;
- the daemon listed it within the last hour. A daemon that could not read its registry lists too little for a moment;
- an instance of it is attached from this machine, or one of its saved tabs belongs to this machine. A roster that cannot be read counts as such a tab.

On a shared home a daemon also lists the projects of the other machines there. That can only keep a login, never end one. A machine or project that is stopped or offline, and a database error, change nothing. The check runs where access changes, before anything in that request that can fail, and at every daemon report. When a project leaves the machine, the login therefore ends at the first report after the hour. Reports repeat about every 11 minutes.

The command has `requested_by: None`. A daemon that answers "already signed out" or "no sign-in is under way" has nothing left to end, also no tab that still has the login, so the server does not ask it again. Any other refusal is logged and asked again after ten minutes. While an instance's state is `Unknown` the daemon still names the person it recorded. If it names nobody, the server remembers who signed in last. Either way the login ends with their access, and the daemon can remove it (Decision 7).

### 11. Older versions

| Older peer | What happens |
| --- | --- |
| Server | Does not echo the capability. The daemon sends nothing new. Tabs with an instance keep running |
| Web bundle | Never sends `codex_instance`, so it creates Default tabs. It shows an instance's tab as a normal Codex tab. It may show the Default login's limits for it |
| Native build | Receives no new frame, ignores the new tab field, launches on Default |
| Daemon and CLI | Offer Default only. The view has `supported: false`, and the machine's section reads "Reboot `<host>` to update it." A tab request with an instance is refused with "`<host>` runs an older APAS without Codex instances. Reboot `<host>` to update it." |
| A CLI with `project_instances_v1`, so 26.11.16 or later, on another machine that shares `.apas` | Keeps this machine's tabs as they are. The locked merge preserves unknown fields, and `project_instances.rs` tests that |
| **A CLI from before that, such as 26.08, on another machine that shares `.apas`** | **Runs the tab on Default.** It does not know which machine a tab belongs to, so it starts every tab in the file. It does not know `codex_instance` either, sets no `CODEX_HOME`, and Codex uses `~/.codex` of its user, which on a shared home is the same Default login. Normally Codex shows its list of conversations, since the tab's own is not there. Its first save at project start also drops the field and the machine, so an updated machine later takes the tab over as a Default tab. The claim on the project prevents this only while an updated machine runs the project. Nothing in this change can prevent it: such a machine has to be updated first, see Migration |
| An `apas` on the same machine that is older than its daemon, as pane host | Keeps the tab's login, see Decision 7. It signals the process group of an exited provider without checking whose the number is by now, so the daemon does not ask it to (`EndExited`) |

## Risks / Trade-offs

- **OpenAI's terms.** See the next section. The notice informs people. It does not make the use permitted.
- **A leaked login.** Anyone with a tab on the machine can copy one. Decision 4 says what would help.
- **Rolling a machine back to an older CLI runs its instance tabs on Default.** The older CLI does not know the field, so it starts them on the owner's login. Close those tabs before a rollback.
- **"Use your own login" is not enforced.** Default stays available to everyone who may run tabs, as today. See question 5.
- **Tabs opened outside APAS's checks.** `apas --headless`, a debugging run in its own process, reads the list but does not hear a sign-out. Its pane hosts are ended with the others. A tab without one loses its login only when the tokens stop working.
- **Codex can change** its app-server messages or the feature name. Both are used in one file. The error text for an unknown method covers the first.
- **Different settings.** An instance does not have the owner's Codex settings. People may notice another default model.

### OpenAI's terms

Read on 2026-12-28. This is a reading of the text, not legal advice.

- [Terms of Use](https://openai.com/policies/terms-of-use/), effective January 1, 2026, for personal accounts: **"You may not share your account credentials or make your account available to anyone else and are responsible for all activities that occur under your account."**
- [Services Agreement](https://openai.com/policies/services-agreement/), effective January 1, 2026, for business accounts: "Customer will not share Account access credentials or individual login credentials between multiple users." and "End User Accounts may only be provisioned to, registered for, and used by, a single End User."
- [Help article on account sharing](https://help.openai.com/en/articles/10471989-openai-account-sharing-policy): "Your OpenAI account is meant for you—the individual who created it."
- The separate [EU terms](https://openai.com/policies/eu-terms-of-use/) were not read.

**The shared use chosen on 2026-12-28 conflicts with these terms.** When one person's tab runs on another person's login, that account is available to someone else. The person who signed in is responsible for what happens under it, and it is their account that is at risk. Storing the login where the machine's owner can read it is close to the same line, even if only its owner uses it. Named instances that each person uses alone fit the terms better, but the design as decided does not enforce that. The existing Default login that project members already share raises the same question today.

## Migration

No data migration. The server, then the web, then the CLI. After each step the older parts behave as before. A machine gains the feature at its daemon reboot, which its owner decides. **Before the first instance is created on a machine, every other machine that shares its home or a project directory with it must run 26.11.16 or later**; an older one would run the instance's tabs on Default (section 11). The Machines page shows each machine's version. A machine that is offline counts too, since it can come back with its old version. On a cluster whose homes are on NFS, `/var/lib/apas/users/<uid>` must exist first. On zoo-005 it does.

To roll back: close the tabs that use an instance, sign out and delete the instances, then roll back CLI, web, server. Rolling back the web or the server alone is safe at any time. An older CLI leaves the instances' directories, logins included, on the disk; remove `<root>` by hand if they were not deleted first.

## Decisions for the owner

**Answered by the owner on 2026-12-28**, after being shown OpenAI's terms:

1. **Do you want other people's logins shared, knowing OpenAI's terms say "You may not share your account credentials or make your account available to anyone else"?** *The owner's answer:* yes, as designed. Everyone who may run tabs on the machine may use every instance there. The owner chose this knowing that the terms conflict with it. The conflict stands: "OpenAI's terms" above, the notice before a sign-in (Decision 8) and task 8.2 stay. Nobody else is asked to sign in before the owner has accepted that risk together with them.
2. **Who may add an instance?** *The owner's answer:* only the machine's owner. The design gives renaming and deleting to the machine's owner as well (Decision 5).

**Not put to the owner.** The recommended answers are adopted as defaults on 2026-12-28. They are not the owner's decisions, and the owner can still change them:

3. **Who may sign out an instance?** *Adopted:* the person who signed in, and the machine's owner. *Otherwise:* everyone who may run tabs there. One line in `may_sign_out`; anyone could then stop other people's tabs.
4. **Should APAS sign a login out when its person loses access to the machine?** *Adopted:* yes. *Otherwise:* it stays, others keep spending it, and the person can only end it at OpenAI. Leave out task 2.6 and one line of the notice.
5. **Should the machine's owner be able to keep others off the Default login?** *Adopted:* not in this change; it stays under today's rules. *Otherwise:* one setting per machine and a check when a tab is created. Without it, people *can* use their own login, but nothing makes them.
