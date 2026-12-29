Read `design.md` first. Decision numbers below refer to it. Texts in quotes there are the exact texts to use.

**Order and ownership.** Part 1 lands first and is small. After it, parts 2, 3, 4 and 5 can run at the same time, each by its own agent, because no file belongs to two of them. Part 6 needs part 5. Part 7 needs parts 2, 3, 4 and 6. Part 8 is last.

| Part | Files it owns | Needs |
| --- | --- | --- |
| 1 Contract | `crates/shared/**`, `packages/protocol/**`, the skeleton of `crates/client-cli/src/codex_instances/mod.rs`, compile fixes elsewhere | nothing |
| 2 Server | `crates/server/**` | 1 |
| 3 CLI: instances | `crates/client-cli/src/codex_instances/**`, `usage.rs`, `host_storage.rs`, `app_host.rs`, `mode/daemon.rs`, `main.rs` | 1 |
| 4 CLI: tabs | `crates/client-cli/src/mode/dual_pane.rs`, `mode/dual_pane/**`, `terminal_pane.rs`, `pane_host.rs`, `transcript.rs`, `transcript/**`, `tui/app.rs` (one field of `AddTabWithConfig`) | 1 (uses the skeleton until 3 lands) |
| 5 Web: data and components | `packages/web/src/lib/store.ts`, `lib/codexInstances.ts`, `lib/usageLimitStatus.ts`, `components/codex/**` | 1 |
| 6 Web: placement | `components/tabs/TabBar.tsx`, `components/tabs/TabbedView.tsx`, `components/tabs/CodexTabLogin.tsx`, `components/mobile/MobileSessionActivity.tsx`, `components/mobile/MobileCodeHome.tsx`, `components/cluster/MachinesView.tsx`, `components/Sidebar.tsx`, `components/overview/ResourceUseRollup.tsx`, their tests. After part 5: the pane summaries in `lib/store.ts` and `lib/usageLimitStatus.ts` | 5 |
| 7 Smoke | a new `scripts/test_codex_instances.py` and its stand-in `codex` | 2, 3, 4, 6 |
| 8 Runbook and rollout | `AGENTS.md`, `README.md` | 7 |

If a part needs a change in another part's file, ask that part's agent for it.

## 1. Contract

- [x] 1.1 Add `crates/shared/src/codex_instances.rs` with the constants, `is_codex_instance_id`, `normalize_codex_instance_name` and the types of Decision 6, and export it from `lib.rs`. Derive `JsonSchema` as `autopilot_prompts.rs` does. Write `Debug` for `CodexDeviceCode` by hand so that it prints `[redacted]`
- [x] 1.2 In `messages.rs`, add the variants and fields of the table in Decision 6. Payloads that the table boxes are boxed. `PaneConfig.codex_instance` and `AddPane.codex_instance` use `#[serde(default, skip_serializing_if = "Option::is_none")]`
- [x] 1.3 Make lists lenient: an instance that does not parse is dropped, and an unknown state reads as `Unknown`
- [x] 1.4 Add the skeleton `crates/client-cli/src/codex_instances/mod.rs` with the signatures of Decision 7. `begin_launch` returns the "no longer exists" text, `paths` returns `None`, `is_usable` returns false
- [x] 1.5 Make the workspace compile: `codex_instance: None` where a `PaneConfig` or `NewPaneSpec` is built, and an arm for each new variant in every exhaustive match. The arms ignore the message until parts 2 and 3 fill them
- [x] 1.6 Fixtures in `packages/protocol/fixtures/`: `server-codex-instances.json` (one signed in by another person, one signed out, one with the viewer's own code), `server-codex-instances-inaccessible.json`, `server-codex-instance-receipt.json`, `web-change-codex-instance-sign-in.json`, `web-change-codex-instance-add.json`, `web-add-pane-codex-instance.json`. Regenerate with `npm run generate` in `packages/protocol`
- [x] 1.7 Tests: names (trim, 40 and 41 characters, "default" in any case, control characters), ids (length, upper case, a path), a `PaneConfig` without the field, the redacted `Debug`, a list with one malformed entry, and that the launch profiles and tab types are unchanged

## 2. Server

- [x] 2.1 `crates/server/src/session/codex_instances.rs`: the last report per machine in memory, and the requests waiting for an answer with a 20-second limit. Model it on `session/autopilot_prompts.rs`. A disconnect answers the waiting ones and keeps the report
- [x] 2.2 `crates/server/src/codex_instances.rs`: `CodexAccess`, `codex_access`, and `may_see`, `may_add`, `may_manage`, `may_sign_in`, `may_cancel`, `may_sign_out`, exactly as in Decision 5. `may_add` is one line with a comment that says how to let everyone add. A database error gives `None`
- [x] 2.3 The same file: build a `CodexInstancesView` for one person. The code goes only to the person who started the sign-in, and a failure only to them. Look up emails from account ids here
- [x] 2.4 `routes/ws_daemon.rs`: echo `codex_instances_v1`; accept a report and a receipt only from a daemon that negotiated it; accept a code only when its link starts with `CODEX_VERIFICATION_URL_PREFIX`; then send views to the people of Decision 6 "Who gets the view"
- [x] 2.5 `routes/ws_web.rs`: negotiate the capability for viewers. Handle `ChangeCodexInstance`: check in this order access, support, online, the action's own rule, the notice version, the name; then forward it with `requested_by` set to the authenticated account. Send views after `Authenticate`, after a session attaches, and when access ends. `routes/ws_cli.rs`: echo the capability for CLIs
- [x] 2.6 `access_changed(user_id)` and a check at every daemon report: sign out logins and cancel sign-ins of people who lost access (Decision 10), and send `accessible: false` to their viewers. Call it from `cluster.rs` (`refresh_member_runtime_access`, `remove_project_member`), `projects.rs` (member removal), `admin.rs` (member removal, suspension in `update_user`) and where a project is deleted or changes owner (`transfer_owner` in all three files). A database error changes nothing
- [x] 2.7 New tabs: `NewPaneSpec.codex_instance`, copied by `pane_config`. In `new_pane_refusal`, after the access checks: a Codex terminal tab only; the target CLI has the capability; the machine has reported; the instance is there and signed in. `RebootPane` gets the last two checks. `handle_update_pane_model` clears the field when the provider changes
- [x] 2.8 Audit rows of Decision 9 through `insert_audit_tx` in a `begin_write` transaction: `codex_instance_added`, `_renamed`, `_deleted`, `_sign_in_started`, `_signed_in`, `_signed_out`. An automatic sign-out carries `"source": "access_ended"` and the account whose login it was
- [x] 2.9 `ws_daemon.rs` and `ws_web.rs` log the parse error of a frame they cannot read, and such an error can quote a value from it. Log only the error's position for these two sockets, so that no code, name or email can appear
- [x] 2.10 Tests, each through the real handlers: every cell of the table in Decision 5 for the machine owner, a cluster member with and without the machine, a project member, and a stranger; the project member asking about another machine of the same owner; the code reaching only its person, on two connections and after a reconnect; a refused notice version; a tab request in each refused case, and one on a login another person signed in; no frame to an older viewer, daemon or CLI; each way access can end, online and offline, and one share of two being revoked; no name, email or code in any audit row

## 3. CLI: instances on the machine

- [x] 3.1 Storage of Decision 1: root selection, private directories, canonical root, `instances.json` under its lock, `config.toml`, leftovers of a delete. Move the local-disk test from `app_host.rs` to `host_storage.rs` and use it in both
- [x] 3.2 Add, rename, delete, with the limit and the name rules. Remember the last 100 request ids and answer a repeated one with its first answer
- [x] 3.3 `codex_instances/app_server.rs`: a small stdio client for a private `codex app-server` (Decision 7), with time limits and an end to the whole process group. Resolve the program as a Codex tab launch does. This is the only file that knows Codex's message names
- [x] 3.4 Sign-in, cancel and `account/read`. The code stays in memory. Codex's error text is cut to 200 characters without control characters
- [x] 3.5 `begin_launch`, `TabLease`, `is_usable`, `paths`, `subscribe`; sign-out and delete in the order of Decision 7
- [x] 3.6 The 5-second check for `auth.json`, by existence only, and an unknown person for a login APAS did not create
- [x] 3.7 `usage.rs`: the Codex limits for a given login file with no environment overrides, cached in `<id>/usage.json`. Refresh with the existing timer, only for instances with a running tab, and once after a sign-in. The Default path does not change
- [x] 3.8 `mode/daemon.rs`: advertise the capability in `ClaimMode::Instances` only; send a report after each registration and on change, at most once a second, only when the server echoed it; handle `ServerToDaemon::CodexInstance` away from the message loop, so that a slow sign-in delays no heartbeat
- [x] 3.9 Tests with a stand-in `codex` script: a sign-in that succeeds, fails, expires, is cancelled, returns a foreign link, or meets a Codex without the method; sign-out with a tab that ends late; a login that Codex leaves behind and one that cannot be removed; a network home refused; a symlinked or open directory refused; a daemon restart during a sign-in; no code or token in the captured log
- [x] 3.10 After the review: an accepted sign-out or delete survives the daemon and has limits; one root per machine; a list that cannot be read; a login replaced in its place; a directory opened to others; no instance's login in a daemon started from its tab; an accepted change is reported before it is answered
- [x] 3.11 After the second review and the end-to-end test: no answer from Codex is no other login; a sign-out through APAS is final, for a deleted instance too; a sign-in after one is checked against the earlier login
- [x] 3.12 A login that disappears is a sign-out, once Codex says so: `/logout` in one tab ends the others, and a renewed, unreadable or briefly missing login ends nothing

## 4. CLI: tabs on an instance

- [x] 4.1 `transcript::CodexHome`, and every function in the table of Decision 3 taking it instead of the user's home. No change of behaviour for Default. Existing tests keep their meaning
- [x] 4.2 `PaneMeta.codex_instance`, restored from and saved to `.apas`, reported in the pane roster, kept on reboot, cleared on a provider switch
- [x] 4.3 `build_pane_env_overrides` takes the tab's paths and sets the variables of Decision 2. `spawn_terminal_pane` calls `begin_launch` first and keeps the `TabLease` with the terminal's handle. An adopted pane host takes one too. All callers go through it: add, restore, reboot, provider switch
- [x] 4.4 `terminal_args_for` finds the Codex home in the `env` it is given, for the direct terminal and the pane host
- [x] 4.5 The transcript watcher groups Codex tabs by home. One slow or failing home does not hold up the others
- [x] 4.6 `active_usage_providers` counts only Codex tabs without an instance
- [x] 4.7 Subscribe to `InstanceEvent`: end the matching terminals, record the status through `launch_status`, report them as exited. At project start, leave tabs with an unusable instance out of the pane hosts to keep, and report them with the status
- [x] 4.8 Advertise the capability in `cli_capabilities`, only for a capable project instance
- [x] 4.9 Tests: the environment for both kinds of tab, with `CODEX_ACCESS_TOKEN` set in the daemon; no start and no fallback when signed out, deleted or from another machine; resume only from the tab's own home; two homes with the same working directory; a sign-out during a launch; another machine's tab keeping the field when this machine saves `.apas`
- [x] 4.10 Run `scripts/macos-check/check.sh` on the result of parts 3 and 4
- [x] 4.11 A process group is signalled only while it is provably the one the terminal started, by the daemon and by the pane host
- [x] 4.12 A tab adopts a pane host only on the same instance and the same sign-in, also when an older `apas` runs the host

## 5. Web: data and components

- [x] 5.1 `lib/codexInstances.ts`: types and lenient parsing, the capability, the notice text and its version, the list of choices for a machine, the preselected one, and all texts of Decision 8. Accept a link only on `https://auth.openai.com/`
- [x] 5.2 `store.ts`: the views by machine, in memory only; `changeCodexInstance(machineId, sessionId, action)`, which returns whether it sent anything; receipts, with "not confirmed" after 25 seconds; `codexInstance` on `AddPaneSpec` and `codex_instance` on `PaneConfig`. Drop a view on `accessible: false`, and all of them on sign-out or an account change. Resend nothing
- [x] 5.3 `lib/usageLimitStatus.ts`: a tab with an instance uses that instance's limits, or none
- [x] 5.4 `components/codex/CodexSignInFlow.tsx`: the notice, the code, and the results. It continues from the store after a reload or a reconnect
- [x] 5.5 `components/codex/CodexInstancePicker.tsx` and `CodexInstancesPanel.tsx`: controls from the flags the server sent, never from a role worked out in the browser. Use `ConfirmDialog` for sign out and delete. Dialog or sheet by `useMobileLayout`. Touch targets of 44 px and fields of 16 px on a phone
- [x] 5.6 Tests: each flag hides its control; the code is shown only when the view carries it; the notice comes first and its version is sent; a foreign link is refused; "Not connected to the server. Nothing was sent."; nothing but ids in browser storage

## 6. Web: placement

- [x] 6.1 `TabBar.tsx`: the login step after Codex, and **Add a login** when there is none yet and `can_add`. Without named instances one click still creates the tab
- [x] 6.2 `MobileSessionActivity.tsx`: the same in the Add agent sheet
- [x] 6.3 `MachinesView.tsx`: the **Codex logins** section, for the owner and in a shared cluster's view
- [x] 6.4 `TabbedView.tsx` and `MobileSessionActivity.tsx`: the instance's name in the toolbar, and **Sign in** on a tab stopped for a sign-out
- [x] 6.5 Tests for each. Look at every state at 1440, 768, 390 and 360 px, light and dark, against a stand-in server

## 7. Verification

- [x] 7.1 The complete gates: Rust workspace, static musl CLI build, protocol, web tests, lint, typecheck and build, native tests unchanged, `openspec validate add-named-codex-instances --strict`. On d1612ab: the CLI suite (815 + 3 tests, 2 ignored), the static musl build, the macOS type check and `openspec validate`. The coordinator ran the others on the same server, shared, web and native code: server and shared (656 + 138), protocol, web (1931) with typecheck, lint and the production build, and native (152)
- [x] 7.2 `scripts/test_codex_instances.py`: a real server and daemon on loopback, temporary accounts and a stand-in `codex`. Three people: the owner, a member, a project member. Add, sign in, use, sign out, revoke, delete, restart the server and the daemon. Afterwards search the server's data and both logs for the stand-in's code, token, names and emails
- [ ] 7.3 With the owner's agreement and one account of their own, on one machine: a real sign-in finished on a phone; a tab that answers; its conversation and limits in APAS while a Default tab works in the same directory; a daemon reboot that keeps the tab; a sign-out that stops it. This checks the assumptions listed in `design.md`. Correct the design where it is wrong
- [ ] 7.4 On two machines that share a home: an instance on each, one project on both, a tab on each

## 8. Runbook and rollout

- [x] 8.1 `AGENTS.md`: a section on Codex instances (storage, who may do what, no isolation, what the server sees, OpenAI's terms, rollback), and corrections where it says that `CODEX_HOME` is the ordinary one. A short part in `README.md` for people who sign in
- [ ] 8.2 The owner answered question 1 in `design.md`: use is shared, although OpenAI's terms conflict with it. Do not ask anyone else to sign in before the owner has accepted that risk together with them
- [ ] 8.3 Deploy the server, then the web, then push the CLI. A machine gains the feature at its next daemon reboot, which its owner decides
- [ ] 8.4 Record the rollout and what was not checked
