## Why

Every Codex tab on a machine uses one Codex login, the machine owner's. When a project is shared, or someone joins a cluster, their Codex tabs spend that one login too. The owner wants several Codex instances on a machine, each with a name and each signed in by a different person with their own account, so that people can use their own login instead of one pool.

## What Changes

- **A machine can have named Codex instances.** Each is a separate Codex home on that machine's local disk with its own login, settings, conversations and usage limits. The existing login stays as "Default" and nothing about it changes. Existing Codex tabs keep using it, with no migration.
- **A person signs in from APAS with their own ChatGPT account**, on their own phone or computer. APAS starts Codex's device-code sign-in on the machine and shows the link and the one-time code to that person only. The login itself never reaches the APAS server.
- **Before signing in, the person reads what it means**: the login is stored on that machine, its owner and the agents there can read it, everyone who may run tabs there can spend its quota, and OpenAI's terms restrict sharing an account.
- **A new Codex tab asks which login to use** when the machine has named instances, on the desktop and on the phone. A tab keeps its instance for life.
- **Use is shared**, as the owner decided on 2026-12-28: whoever may run tabs on the machine may use every instance there. The existing runtime-access checks decide it.
- **The machine owner adds, names and deletes instances.** Whoever may run tabs there may sign in to one that is signed out. The person who signed in, or the machine owner, may sign it out. The server enforces each rule.
- **When the person who signed in loses access to the machine, APAS signs their login out there**, at once or when the machine next connects.
- **No new launch profile.** Instances use `terminal:codex:official:default`, so saved allowlists keep working.
- **Older versions keep working.** A machine, server or browser without `codex_instances_v1` behaves as today. Such a machine offers only its Default login.

**OpenAI's terms conflict with shared use.** They say "You may not share your account credentials or make your account available to anyone else". The design follows the owner's decision and says this openly: see "OpenAI's terms" in `design.md`, and the first question there.

## Capabilities

### New Capabilities

- `codex-instances`: named Codex instances on a machine, their storage, sign-in and sign-out, who may do what, choosing one for a tab, and what happens when access ends.

### Modified Capabilities

- `shared-cluster-membership`: a member may sign in and out of a named Codex instance with their own account. Today the requirement forbids members any provider credential change.
- `cluster-usage-reporting`: a member may see the limits of the named Codex instances they can use, still never those of the owner's Default login.
- `web-project-workspace`: choosing Codex in the new-tab control can open one more step, which login to use.

## Impact

- `crates/shared`: new `codex_instances.rs`; two daemon frames, one server-to-daemon frame, one viewer request, two viewer frames; an optional field on `PaneConfig` and on `AddPane`.
- `packages/protocol`: regenerated schema and types, fixtures.
- `crates/server`: new `codex_instances.rs` and `session/codex_instances.rs`; handlers in `ws_daemon.rs` and `ws_web.rs`; calls where access changes. No table and no column. Audit rows only.
- `crates/client-cli`: new `codex_instances/` module (storage, registry, sign-in, sign-out); the Codex home passed through launch, conversation lookup and usage limits instead of a fixed `~/.codex`.
- `packages/web`: a store slice, a login picker, a sign-in flow, a management panel; small changes in the tab bar, the phone's Add agent sheet and the Machines page.
- `packages/mobile` (native): no change. nginx: no change, because no route is added.
- Deployment order: server, web, then CLI. A machine gains the feature when its daemon is rebooted.
