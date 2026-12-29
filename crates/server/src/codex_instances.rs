//! Who may see and change a machine's named Codex instances, and what each
//! person is shown. The machine's daemon owns the list and reports it; this
//! module decides every request about it and builds every view of it. The
//! design record is `openspec/changes/add-named-codex-instances/`, Decisions
//! 5, 6, 9 and 10.
//!
//! The same functions fill the `can_` flags of a view and decide a request
//! ([`refusal`]), so a control that is shown is one that is allowed. A hidden
//! control is never the check.
//!
//! Views, requests and reports can carry a name, an email or a one-time code.
//! Log lines and audit rows here carry ids only.

use crate::open_state::TabOwners;
use crate::routes::ws_web::machine_label;
use crate::session::codex_instances::{
    CodexLoginEnd, CodexMachineState, CodexRequest, CodexRequestOrigin, CodexRequester,
    CodexViewDelivery,
};
use crate::session::codex_people::NOBODY;
use crate::session::instances::PaneOwner;
use crate::state::AppState;
use shared::{
    is_codex_instance_id, normalize_codex_instance_name, CodexDeviceCode, CodexInstanceAction,
    CodexInstanceReport, CodexInstanceView, CodexInstancesView, CodexMachineReport,
    CodexSignInState, CodexSigningIn, ServerToWeb, WebToServer, CODEX_INSTANCES_CAPABILITY,
    CODEX_INSTANCES_MAX, CODEX_INSTANCE_NAME_MAX_CHARS, CODEX_SIGN_IN_NOTICE_VERSION,
    CODEX_VERIFICATION_URL_PREFIX,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use uuid::Uuid;

/// How long a daemon has to answer one request.
pub(crate) const RECEIPT_WAIT: Duration = Duration::from_secs(20);

/// The one answer about a machine the person has no access to, and about a
/// machine that does not exist.
pub(crate) const NO_ACCESS: &str = "You cannot use Codex instances on this machine.";
pub(crate) const NOTICE_CHANGED: &str = "Reload the page to read the current sign-in notice.";
/// The two answers that say there is nothing left to end. The daemon gives
/// the same ones.
const ALREADY_SIGNED_OUT: &str = "This Codex login is already signed out.";
const NO_SIGN_IN: &str = "No sign-in to this Codex login is under way.";
/// Shown for an existing tab. The CLI shows the same two texts.
pub(crate) const TAB_SIGNED_OUT: &str =
    "This tab's Codex instance is signed out. Sign in to it, then reboot this tab's agent.";
pub(crate) const TAB_INSTANCE_GONE: &str =
    "This tab's Codex instance no longer exists on this machine. Close this tab and open a new one.";

// ---------------------------------------------------------------------------
// Who may do what (design Decision 5)
// ---------------------------------------------------------------------------

/// How a person reaches a machine's instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CodexAccess {
    None,
    User,
    MachineOwner,
}

/// `MachineOwner`: the machine's daemon is registered under this account.
/// `User`: an active member of that account's cluster who may use this
/// machine; or, with a session: that account hosts the session, this machine
/// runs or lists the session's project, and the person has runtime access to
/// it there. `None`: anything else, and any database error.
pub(crate) async fn codex_access(
    state: &AppState,
    user_id: Uuid,
    machine_id: Uuid,
    session_id: Option<Uuid>,
) -> CodexAccess {
    find_access(state, user_id, machine_id, session_id.as_slice())
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%user_id, %machine_id, %error, "could not read access to a machine's Codex instances");
            CodexAccess::None
        })
}

/// [`codex_access`] through any of `session_ids`, telling a database error
/// from "no access".
async fn find_access(
    state: &AppState,
    user_id: Uuid,
    machine_id: Uuid,
    session_ids: &[Uuid],
) -> anyhow::Result<CodexAccess> {
    let Some(owner) = state.sessions.daemon_owner(&machine_id) else {
        return Ok(CodexAccess::None);
    };
    let user = user_id.to_string();
    let active = state
        .db
        .get_user_by_id(&user)
        .await?
        .is_some_and(|user| user.is_active());
    if !active {
        return Ok(CodexAccess::None);
    }
    if owner == user_id {
        return Ok(CodexAccess::MachineOwner);
    }
    let owner = owner.to_string();
    if state.db.is_active_cluster_member(&owner, &user).await?
        && state
            .db
            .cluster_member_can_use_machine(&owner, &user, &machine_id.to_string())
            .await?
    {
        return Ok(CodexAccess::User);
    }
    for session_id in session_ids {
        if session_reaches_machine(state, *session_id, &user, &owner, machine_id).await? {
            return Ok(CodexAccess::User);
        }
    }
    Ok(CodexAccess::None)
}

/// Whether the session gives this person the use of `machine_id`.
///
/// `check_session_runtime_access` does not look at the machine when the
/// project's owner hosts the session: a project role is then enough. By
/// itself it would open every machine of that owner, so the account and the
/// project are checked against the machine first.
async fn session_reaches_machine(
    state: &AppState,
    session_id: Uuid,
    user_id: &str,
    machine_owner: &str,
    machine_id: Uuid,
) -> anyhow::Result<bool> {
    let session = session_id.to_string();
    let Some(row) = state.db.get_session(&session).await? else {
        return Ok(false);
    };
    if row.user_id != machine_owner {
        return Ok(false);
    }
    let project_id = row.project_id.unwrap_or(row.id);
    if !state
        .sessions
        .machine_has_project(&machine_id, &session_id, &project_id)
    {
        return Ok(false);
    }
    state
        .db
        .check_session_runtime_access(&session, user_id, Some(&machine_id.to_string()))
        .await
}

/// See the names, states, accounts and limits.
fn may_see(access: CodexAccess) -> bool {
    access != CodexAccess::None
}

/// Add an instance. To let everyone with access add one, change this line to
/// `access != CodexAccess::None`. The web shows the control from `can_add`,
/// which comes from here, so nothing else changes.
fn may_add(access: CodexAccess) -> bool {
    access == CodexAccess::MachineOwner
}

/// Rename or delete an instance.
fn may_manage(access: CodexAccess) -> bool {
    access == CodexAccess::MachineOwner
}

/// Sign in to a signed-out instance.
fn may_sign_in(access: CodexAccess) -> bool {
    access != CodexAccess::None
}

/// Cancel the sign-in that `started_by` started.
fn may_cancel(access: CodexAccess, user_id: Uuid, started_by: Uuid) -> bool {
    match access {
        CodexAccess::None => false,
        CodexAccess::User => started_by == user_id,
        CodexAccess::MachineOwner => true,
    }
}

/// Sign out the login of `signed_in_by`. Nobody but the machine's owner can
/// sign out a login whose person is not known.
fn may_sign_out(access: CodexAccess, user_id: Uuid, signed_in_by: Option<Uuid>) -> bool {
    match access {
        CodexAccess::None => false,
        CodexAccess::User => signed_in_by == Some(user_id),
        CodexAccess::MachineOwner => true,
    }
}

fn older_apas(host: &str) -> String {
    format!("{host} runs an older APAS without Codex instances. Reboot {host} to update it.")
}

fn not_reported(host: &str) -> String {
    format!("{host} has not reported its Codex instances yet. Try again in a moment.")
}

/// Why `user_id`, who reaches the machine as `access`, may not do `action`
/// now, or `None` when they may. It fills a view's flags and decides the
/// request itself. The caller has answered [`CodexAccess::None`] already; the
/// notice version and the name are checked after this.
fn refusal(
    machine: &CodexMachineState,
    host: &str,
    access: CodexAccess,
    user_id: Uuid,
    action: &CodexInstanceAction,
) -> Option<String> {
    if !machine.supported {
        return Some(older_apas(host));
    }
    if !machine.online {
        return Some(format!("{host} is offline. Nothing was changed."));
    }
    let Some(report) = machine.report.as_deref() else {
        return Some(not_reported(host));
    };
    let find = |instance_id: &str| {
        report
            .instances
            .iter()
            .find(|instance| instance.instance_id == instance_id)
            .ok_or_else(|| "This Codex login no longer exists on this machine.".to_string())
    };
    let unavailable = || match &report.unavailable_reason {
        Some(reason) => Err(reason.clone()),
        None => Ok(()),
    };
    let decide = || -> Result<(), String> {
        match action {
            CodexInstanceAction::Add { .. } => {
                if !may_add(access) {
                    return Err("Only this machine's owner can add a Codex login.".into());
                }
                unavailable()?;
                if report.instances.len() >= CODEX_INSTANCES_MAX {
                    return Err(format!(
                        "This machine has {CODEX_INSTANCES_MAX} Codex logins, the most it can keep. Delete one first."
                    ));
                }
            }
            CodexInstanceAction::Rename { instance_id, .. }
            | CodexInstanceAction::Delete { instance_id } => {
                if !may_manage(access) {
                    return Err(
                        "Only this machine's owner can rename or delete a Codex login.".into(),
                    );
                }
                find(instance_id)?;
            }
            CodexInstanceAction::SignIn { instance_id, .. } => {
                if !may_sign_in(access) {
                    return Err(NO_ACCESS.into());
                }
                unavailable()?;
                let instance = find(instance_id)?;
                if instance.pending.is_some() {
                    return Err("A sign-in to this Codex login is already under way.".into());
                }
                match instance.state {
                    CodexSignInState::SignedOut => {}
                    CodexSignInState::SignedIn => {
                        return Err(
                            "This Codex login is already signed in. Sign it out first.".into()
                        )
                    }
                    CodexSignInState::Unknown => {
                        return Err("This Codex login cannot be signed in to now.".into())
                    }
                }
            }
            CodexInstanceAction::CancelSignIn { instance_id } => {
                let Some(pending) = &find(instance_id)?.pending else {
                    return Err(NO_SIGN_IN.into());
                };
                if !may_cancel(access, user_id, pending.requested_by) {
                    return Err(
                        "Only the person who started this sign-in, or this machine's owner, can cancel it."
                            .into(),
                    );
                }
            }
            CodexInstanceAction::SignOut { instance_id } => {
                let instance = find(instance_id)?;
                if instance.state == CodexSignInState::SignedOut {
                    return Err(ALREADY_SIGNED_OUT.into());
                }
                if !may_sign_out(access, user_id, instance.signed_in_by) {
                    return Err(
                        "Only the person who signed in, or this machine's owner, can sign this Codex login out."
                            .into(),
                    );
                }
            }
        }
        Ok(())
    };
    decide().err()
}

// ---------------------------------------------------------------------------
// What each person is shown (design Decision 6)
// ---------------------------------------------------------------------------

/// One machine's instances with the emails of the accounts in them: what
/// every person's view is built from.
struct MachineFacts {
    machine: CodexMachineState,
    host: String,
    emails: HashMap<Uuid, String>,
}

/// Read what the views of `machine_id` are built from. `None` when there is
/// nothing to show: no daemon has registered for it, or it supports instances
/// and has not reported them. Its list is then unknown, and an empty one
/// would say that it has none.
async fn machine_facts(state: &AppState, machine_id: Uuid) -> Option<MachineFacts> {
    let machine = state.sessions.codex_machine(&machine_id)?;
    if machine.supported && machine.report.is_none() {
        return None;
    }
    let mut people = HashSet::from([machine.owner]);
    if let Some(report) = &machine.report {
        people.extend(
            report
                .instances
                .iter()
                .filter_map(|instance| instance.signed_in_by),
        );
    }
    let mut emails = HashMap::new();
    for person in people {
        match state.db.get_user_by_id(&person.to_string()).await {
            Ok(Some(user)) => {
                emails.insert(person, user.email);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(user_id = %person, %error, "could not read an account for a Codex view")
            }
        }
    }
    Some(MachineFacts {
        machine,
        host: machine_label(state, machine_id),
        emails,
    })
}

/// What a person who lost access is sent.
fn no_view() -> CodexInstancesView {
    CodexInstancesView {
        accessible: false,
        online: false,
        supported: false,
        is_owner: false,
        owner_email: None,
        unavailable_reason: None,
        can_add: false,
        instances: Vec::new(),
    }
}

/// The machine as `user_id` may see it.
fn build_view(facts: &MachineFacts, access: CodexAccess, user_id: Uuid) -> CodexInstancesView {
    if !may_see(access) {
        return no_view();
    }
    let machine = &facts.machine;
    let allowed = |action: CodexInstanceAction| {
        refusal(machine, &facts.host, access, user_id, &action).is_none()
    };
    let instances = machine
        .report
        .iter()
        .flat_map(|report| &report.instances)
        .map(|instance| instance_view(facts, user_id, instance, &allowed))
        .collect();
    CodexInstancesView {
        accessible: true,
        online: machine.online,
        supported: machine.supported,
        is_owner: access == CodexAccess::MachineOwner,
        owner_email: facts.emails.get(&machine.owner).cloned(),
        unavailable_reason: machine
            .report
            .as_ref()
            .and_then(|report| report.unavailable_reason.clone()),
        can_add: allowed(CodexInstanceAction::Add {
            name: String::new(),
        }),
        instances,
    }
}

fn instance_view(
    facts: &MachineFacts,
    user_id: Uuid,
    instance: &CodexInstanceReport,
    allowed: &impl Fn(CodexInstanceAction) -> bool,
) -> CodexInstanceView {
    let instance_id = || instance.instance_id.clone();
    CodexInstanceView {
        instance_id: instance_id(),
        name: instance.name.clone(),
        state: instance.state,
        signed_in_by_email: instance
            .signed_in_by
            .and_then(|person| facts.emails.get(&person).cloned()),
        signed_in_by_me: instance.signed_in_by == Some(user_id),
        signed_in_at: instance.signed_in_at.clone(),
        account: instance.account.clone(),
        limits: instance.limits.clone(),
        running_tabs: instance.running_tabs,
        // The code is for the person who asked for it and for nobody else,
        // the machine's owner included: whoever types it at OpenAI signs
        // their own account in here.
        signing_in: instance.pending.as_ref().map(|pending| {
            let mine = pending.requested_by == user_id;
            CodexSigningIn {
                mine,
                code: pending.code.clone().filter(|_| mine),
            }
        }),
        failure: instance
            .failure
            .as_ref()
            .filter(|failure| failure.requested_by == user_id)
            .map(|failure| failure.message.clone()),
        can_sign_in: allowed(CodexInstanceAction::SignIn {
            instance_id: instance_id(),
            notice: CODEX_SIGN_IN_NOTICE_VERSION,
        }),
        can_cancel: allowed(CodexInstanceAction::CancelSignIn {
            instance_id: instance_id(),
        }),
        can_sign_out: allowed(CodexInstanceAction::SignOut {
            instance_id: instance_id(),
        }),
        can_rename: allowed(CodexInstanceAction::Rename {
            instance_id: instance_id(),
            name: String::new(),
        }),
        can_delete: allowed(CodexInstanceAction::Delete {
            instance_id: instance_id(),
        }),
    }
}

/// Bring what `viewers` see of `machine_id` up to date: its view for each one
/// who has access to it, by their account or through a session they are
/// attached to, and the frame that clears it for each one who was shown it
/// and no longer has. Returns the ones whose queue was full.
async fn show_machine(
    state: &AppState,
    machine_id: Uuid,
    viewers: &[(Uuid, Uuid)],
) -> Vec<(Uuid, Uuid)> {
    if viewers.is_empty() {
        return Vec::new();
    }
    let _guard = state.sessions.codex_view_guard(machine_id).await;
    let facts = machine_facts(state, machine_id).await;
    let mut unreached = Vec::new();
    for &(connection_id, user_id) in viewers {
        // A session known to be of another machine's project says nothing
        // about this one, and costs no database read.
        let sessions: Vec<Uuid> = state
            .sessions
            .sessions_viewed_by(&connection_id)
            .into_iter()
            .filter(|session_id| {
                state
                    .sessions
                    .project_for_session(session_id)
                    .is_none_or(|project_id| {
                        state
                            .sessions
                            .machine_has_project(&machine_id, session_id, &project_id)
                    })
            })
            .collect();
        let access = match find_access(state, user_id, machine_id, &sessions).await {
            Ok(access) => access,
            // It keeps what it has and is asked about again. A failed read is
            // not a revocation, and it is shown nothing new either.
            Err(error) => {
                tracing::warn!(%user_id, %machine_id, %error, "could not read access for a Codex view");
                unreached.push((connection_id, user_id));
                continue;
            }
        };
        // The connection may have signed in to another account meanwhile,
        // which was shown its own views then.
        if state.sessions.get_web_user(&connection_id) != Some(user_id) {
            continue;
        }
        let view = match &facts {
            Some(facts) => build_view(facts, access, user_id),
            None if may_see(access) => continue,
            None => no_view(),
        };
        if state
            .sessions
            .queue_codex_view(connection_id, machine_id, view)
            == CodexViewDelivery::Full
        {
            unreached.push((connection_id, user_id));
        }
    }
    unreached
}

/// [`show_machine`], and again a little later for a connection whose queue
/// was full or whose access could not be read. A frame that clears a machine
/// must not be lost to such a moment: nothing else would make the page drop
/// the names it has.
async fn show_machine_reliably(state: &AppState, machine_id: Uuid, viewers: &[(Uuid, Uuid)]) {
    let mut unreached = show_machine(state, machine_id, viewers).await;
    if unreached.is_empty() {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            unreached = show_machine(&state, machine_id, &unreached).await;
            if unreached.is_empty() {
                return;
            }
        }
    });
}

/// Something about `machine_id` changed: its list, its connection, its owner
/// or its projects. Tell everyone who may see it.
pub(crate) async fn machine_changed(state: &AppState, machine_id: Uuid) {
    show_machine_reliably(state, machine_id, &state.sessions.codex_viewers()).await;
}

/// A connection signed in: show it every machine its account may use, and
/// clear what an earlier account on it was shown.
pub(crate) async fn viewer_signed_in(state: &AppState, connection_id: Uuid, user_id: Uuid) {
    if !state
        .sessions
        .web_supports_capability(&connection_id, CODEX_INSTANCES_CAPABILITY)
    {
        return;
    }
    show_every_machine(state, &[(connection_id, user_id)]).await;
}

/// A connection attached `session_id`: show it the machines that run or list
/// the project.
pub(crate) async fn viewer_attached(
    state: &AppState,
    connection_id: Uuid,
    user_id: Uuid,
    session_id: Uuid,
    project_id: &str,
) {
    if !state
        .sessions
        .web_supports_capability(&connection_id, CODEX_INSTANCES_CAPABILITY)
    {
        return;
    }
    for machine_id in state.sessions.codex_machine_ids() {
        if state
            .sessions
            .machine_has_project(&machine_id, &session_id, project_id)
        {
            show_machine_reliably(state, machine_id, &[(connection_id, user_id)]).await;
        }
    }
}

async fn show_every_machine(state: &AppState, viewers: &[(Uuid, Uuid)]) {
    let mut machines = state.sessions.codex_machine_ids();
    for (connection_id, _) in viewers {
        machines.extend(state.sessions.codex_machines_shown_to(connection_id));
    }
    machines.sort();
    machines.dedup();
    for machine_id in machines {
        show_machine_reliably(state, machine_id, viewers).await;
    }
}

// ---------------------------------------------------------------------------
// A person's request
// ---------------------------------------------------------------------------

/// `ChangeCodexInstance`: decide one change and forward it to the machine's
/// daemon. The requesting connection gets exactly one `CodexInstanceReceipt`:
/// a refusal with its reason, the daemon's answer, or that the machine did not
/// confirm it within `receipt_wait` ([`RECEIPT_WAIT`]; tests shorten it).
/// Nothing is ever sent twice.
pub(crate) async fn change_requested(
    state: &AppState,
    connection_id: Uuid,
    command: WebToServer,
    receipt_wait: Duration,
) {
    let WebToServer::ChangeCodexInstance {
        machine_id,
        session_id,
        request_id,
        action,
    } = command
    else {
        return;
    };
    // The authenticated account of the connection, never one a frame names.
    let Some(user_id) = state.sessions.get_web_user(&connection_id) else {
        return;
    };
    // Checked first: everything below is answered with a frame that only a
    // connection that negotiated Codex instances is ever sent.
    let invalid = if !state
        .sessions
        .web_supports_capability(&connection_id, CODEX_INSTANCES_CAPABILITY)
    {
        Some("This client did not negotiate Codex instances; reload it after updating the web deployment")
    } else if request_id.is_empty() || request_id.len() > shared::AUTOPILOT_REQUEST_ID_MAX_BYTES {
        Some("Invalid Codex instance request identifier")
    } else {
        None
    };
    if let Some(message) = invalid {
        state
            .sessions
            .send_to_web(
                &connection_id,
                ServerToWeb::Error {
                    message: message.to_string(),
                },
            )
            .await;
        return;
    }
    // By connection: the id is the client's own, and another tab of the same
    // person may have picked it too.
    if !state
        .sessions
        .claim_autopilot_request(user_id, &format!("codex:{connection_id}:{request_id}"))
    {
        tracing::debug!(%machine_id, "ignoring a repeated Codex instance request");
        return;
    }
    let requester = CodexRequester {
        connection_id,
        user_id,
        request_id,
    };
    let refused = match decide_change(state, user_id, machine_id, session_id, action).await {
        Ok((owner, action)) => match state.sessions.send_codex_command(
            machine_id,
            owner,
            CodexRequestOrigin::Person(requester.clone()),
            action,
        ) {
            Some(id) => {
                let state = state.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(receipt_wait).await;
                    state.sessions.give_up_codex_request(&id);
                });
                return;
            }
            // Its connection closed after the check, or takes nothing more.
            None => format!(
                "{} is offline. Nothing was changed.",
                machine_label(state, machine_id)
            ),
        },
        Err(reason) => reason,
    };
    state.sessions.answer_codex_requester(
        &requester,
        ServerToWeb::CodexInstanceReceipt {
            machine_id,
            request_id: requester.request_id.clone(),
            accepted: false,
            reason: Some(refused),
            instance_id: None,
        },
    );
}

/// Decide one change. `Ok` is the machine's owner and the action to forward,
/// with its name trimmed.
async fn decide_change(
    state: &AppState,
    user_id: Uuid,
    machine_id: Uuid,
    session_id: Option<Uuid>,
    action: CodexInstanceAction,
) -> Result<(Uuid, CodexInstanceAction), String> {
    let access = codex_access(state, user_id, machine_id, session_id).await;
    if !may_see(access) {
        return Err(NO_ACCESS.into());
    }
    let machine = state
        .sessions
        .codex_machine(&machine_id)
        .ok_or_else(|| NO_ACCESS.to_string())?;
    let host = machine_label(state, machine_id);
    if let Some(reason) = refusal(&machine, &host, access, user_id, &action) {
        return Err(reason);
    }
    let action = match action {
        CodexInstanceAction::SignIn { notice, .. } if notice != CODEX_SIGN_IN_NOTICE_VERSION => {
            return Err(NOTICE_CHANGED.into())
        }
        CodexInstanceAction::Add { name } => CodexInstanceAction::Add {
            name: normalize_codex_instance_name(&name)?,
        },
        CodexInstanceAction::Rename { instance_id, name } => CodexInstanceAction::Rename {
            instance_id,
            name: normalize_codex_instance_name(&name)?,
        },
        other => other,
    };
    Ok((machine.owner, action))
}

// ---------------------------------------------------------------------------
// What a daemon sends
// ---------------------------------------------------------------------------

/// The most characters kept of what a daemon says in a sentence, and of
/// anything else it names. The second holds the longest email address.
const SENTENCE_MAX_CHARS: usize = 500;
const LABEL_MAX_CHARS: usize = 254;
/// A longer code or link is no code to type and no page to open.
const USER_CODE_MAX_CHARS: usize = 32;
const LINK_MAX_CHARS: usize = 200;

fn cut(text: &mut String, most: usize) {
    if let Some((end, _)) = text.char_indices().nth(most) {
        text.truncate(end);
    }
}

fn is_time(text: &str) -> bool {
    text.len() <= 40 && chrono::DateTime::parse_from_rfc3339(text).is_ok()
}

fn is_usable_code(code: &CodexDeviceCode) -> bool {
    code.verification_url
        .starts_with(CODEX_VERIFICATION_URL_PREFIX)
        && code.verification_url.chars().count() <= LINK_MAX_CHARS
        && (1..=USER_CODE_MAX_CHARS).contains(&code.user_code.chars().count())
        && is_time(&code.expires_at)
}

/// The report as it may be kept: at most [`CODEX_INSTANCES_MAX`] instances,
/// each with a valid id of its own, no text longer than a real one can be, and
/// no code whose link leads anywhere but OpenAI's sign-in host. Such a sign-in
/// stays, without a code, so that it can be cancelled. Who is named in it is
/// checked when it is stored.
fn bounded_report(machine_id: Uuid, mut report: CodexMachineReport) -> CodexMachineReport {
    let mut seen = HashSet::new();
    report.instances.retain(|instance| {
        is_codex_instance_id(&instance.instance_id) && seen.insert(instance.instance_id.clone())
    });
    report.instances.truncate(CODEX_INSTANCES_MAX);
    if let Some(reason) = &mut report.unavailable_reason {
        cut(reason, SENTENCE_MAX_CHARS);
    }
    for instance in &mut report.instances {
        cut(&mut instance.name, CODEX_INSTANCE_NAME_MAX_CHARS);
        instance.signed_in_at.take_if(|at| !is_time(at));
        if let Some(failure) = &mut instance.failure {
            cut(&mut failure.message, SENTENCE_MAX_CHARS);
        }
        let account = instance.account.as_mut();
        let limits = instance.limits.as_mut();
        let labels = account
            .into_iter()
            .flat_map(|account| [&mut account.email, &mut account.plan])
            .chain(limits.into_iter().flat_map(|limits| {
                let windows = [&mut limits.five_hour, &mut limits.seven_day];
                let resets = windows
                    .into_iter()
                    .flatten()
                    .map(|window| &mut window.resets_at);
                if let Some(limited) = &mut limits.usage_limited {
                    cut(&mut limited.window, LABEL_MAX_CHARS);
                }
                let limited = limits.usage_limited.as_mut();
                resets.chain([&mut limits.fetched_at]).chain(
                    limited
                        .into_iter()
                        .flat_map(|limited| [&mut limited.resets_at, &mut limited.model]),
                )
            }));
        for label in labels.flatten() {
            cut(label, LABEL_MAX_CHARS);
        }
        if let Some(pending) = &mut instance.pending {
            if pending.code.take_if(|code| !is_usable_code(code)).is_some() {
                tracing::warn!(%machine_id, instance_id = %instance.instance_id, "dropped a Codex sign-in code that is malformed or whose link is not OpenAI's");
            }
        }
    }
    report
}

/// `CodexInstances`: the whole list of `machine_id`, from a daemon registered
/// under `account`. It replaces the last one, ends the logins of people who
/// lost access meanwhile, and is shown to everyone who may see it. Whom it
/// names is believed as `session/codex_people.rs` says.
pub(crate) async fn reported(
    state: &AppState,
    machine_id: Uuid,
    account: Uuid,
    report: CodexMachineReport,
) {
    if !state
        .sessions
        .daemon_supports_capability(&machine_id, CODEX_INSTANCES_CAPABILITY)
    {
        tracing::debug!(%machine_id, "ignoring Codex instances from a daemon that did not negotiate them");
        return;
    }
    let report = bounded_report(machine_id, report);
    let mut access = HashMap::new();
    for person in state
        .sessions
        .codex_people_to_check(&machine_id, account, &report)
    {
        match keeps_login(state, person, machine_id, account).await {
            Ok(keeps) => {
                access.insert(person, keeps);
            }
            // Asked again at the next report.
            Err(error) => {
                tracing::warn!(%machine_id, user_id = %person, %error, "could not check the access behind a Codex login")
            }
        }
    }
    for (instance_id, person) in state
        .sessions
        .store_codex_report(machine_id, account, report, &access)
    {
        audit(
            state,
            account,
            person,
            "codex_instance_signed_in",
            serde_json::json!({ "machine_id": machine_id, "instance_id": instance_id }),
        )
        .await;
    }
    end_lost_logins(state, machine_id, None).await;
    machine_changed(state, machine_id).await;
}

/// `CodexInstanceReceipt`: a daemon's answer to one command. Only the
/// connection that asked is told, under the id it chose.
pub(crate) async fn answered(
    state: &AppState,
    machine_id: Uuid,
    id: &str,
    accepted: bool,
    mut reason: Option<String>,
    instance_id: Option<String>,
) {
    if let Some(reason) = &mut reason {
        cut(reason, SENTENCE_MAX_CHARS);
    }
    let Some((request, waiting)) = state.sessions.take_codex_request(&machine_id, id, accepted)
    else {
        tracing::debug!(%machine_id, "nothing is waiting for this Codex instance answer");
        return;
    };
    let instance_id = instance_id.filter(|id| is_codex_instance_id(id));
    if let Some(requester) = waiting {
        state.sessions.answer_codex_requester(
            &requester,
            ServerToWeb::CodexInstanceReceipt {
                machine_id,
                request_id: requester.request_id.clone(),
                accepted,
                reason: reason.clone(),
                instance_id: instance_id.clone(),
            },
        );
    }
    if !accepted {
        end_refused(state, machine_id, &request, reason.as_deref());
        return;
    }
    let (action, instance_id, notice) = match request.action {
        CodexInstanceAction::Add { .. } => ("codex_instance_added", instance_id, None),
        CodexInstanceAction::Rename { instance_id, .. } => {
            ("codex_instance_renamed", Some(instance_id), None)
        }
        CodexInstanceAction::Delete { instance_id } => {
            ("codex_instance_deleted", Some(instance_id), None)
        }
        CodexInstanceAction::SignIn {
            instance_id,
            notice,
        } => (
            "codex_instance_sign_in_started",
            Some(instance_id),
            Some(notice),
        ),
        CodexInstanceAction::SignOut { instance_id } => {
            ("codex_instance_signed_out", Some(instance_id), None)
        }
        // A sign-in that did not happen left nothing on the machine.
        CodexInstanceAction::CancelSignIn { .. } => return,
    };
    let mut details = serde_json::json!({ "machine_id": machine_id, "instance_id": instance_id });
    if let Some(notice) = notice {
        details["notice"] = notice.into();
    }
    // Nobody asked for an automatic sign-out. It is recorded as the machine
    // owner's, in whose cluster it happened, and names the account whose login
    // it was.
    let actor = match request.origin {
        CodexRequestOrigin::Person(requester) => requester.user_id,
        CodexRequestOrigin::AccessEnded { person, known } => {
            let new = instance_id.as_deref().is_none_or(|instance_id| {
                state
                    .sessions
                    .record_codex_sign_out(&machine_id, instance_id, person)
            });
            if !new {
                return;
            }
            details["source"] = "access_ended".into();
            if known {
                details["user_id"] = person.to_string().into();
            }
            request.owner
        }
        // It only ever cancels a sign-in.
        CodexRequestOrigin::NotAsked => return,
    };
    audit(state, request.owner, actor, action, details).await;
}

/// A machine did not do what the server itself asked for. When nothing was
/// left to end, that is what was wanted: it is not asked again.
fn end_refused(state: &AppState, machine_id: Uuid, request: &CodexRequest, reason: Option<&str>) {
    let person = match request.origin {
        CodexRequestOrigin::Person(_) => return,
        CodexRequestOrigin::AccessEnded { person, .. } => person,
        CodexRequestOrigin::NotAsked => NOBODY,
    };
    let (instance_id, end, nothing_left) = match &request.action {
        CodexInstanceAction::SignOut { instance_id } => {
            (instance_id, CodexLoginEnd::SignOut, ALREADY_SIGNED_OUT)
        }
        CodexInstanceAction::CancelSignIn { instance_id } => {
            (instance_id, CodexLoginEnd::CancelSignIn, NO_SIGN_IN)
        }
        _ => return,
    };
    if reason == Some(nothing_left) {
        state
            .sessions
            .codex_login_ended(&machine_id, instance_id, person, end);
    } else {
        tracing::warn!(%machine_id, %instance_id, ?end, "a machine refused to end a Codex login or sign-in");
    }
}

/// One audit row in the machine owner's cluster. The system administrator
/// reads these and may have no access to the machine, so `details` never has
/// a name, an email or a code.
async fn audit(
    state: &AppState,
    machine_owner: Uuid,
    actor: Uuid,
    action: &str,
    details: serde_json::Value,
) {
    if let Err(error) = state
        .db
        .record_audit(
            &actor.to_string(),
            action,
            "cluster",
            &machine_owner.to_string(),
            Some(details),
        )
        .await
    {
        tracing::warn!(%machine_owner, action, %error, "could not record a Codex instance change");
    }
}

// ---------------------------------------------------------------------------
// When access ends (design Decision 10)
// ---------------------------------------------------------------------------

/// Whether `person` still has a way to `machine_id`, whose owner is `owner`:
/// they own it, they are a member of its cluster who may use it, or they have
/// a role in a project of its owner that it hosts. These are the ways that
/// [`codex_access`] lets them in, except that the project does not have to be
/// open in front of them, and that a project which is only stopped, or that
/// the daemon left out of its list a moment ago, still counts. A suspended
/// project lets nobody in, so it does not.
async fn keeps_login(
    state: &AppState,
    person: Uuid,
    machine_id: Uuid,
    owner: Uuid,
) -> anyhow::Result<bool> {
    if person == owner {
        return Ok(true);
    }
    let (person, owner) = (person.to_string(), owner.to_string());
    let active = state
        .db
        .get_user_by_id(&person)
        .await?
        .is_some_and(|user| user.is_active());
    if !active {
        return Ok(false);
    }
    if state
        .db
        .cluster_member_can_use_machine(&owner, &person, &machine_id.to_string())
        .await?
    {
        return Ok(true);
    }
    for project_id in state.db.active_projects_shared_by(&owner, &person).await? {
        if hosts_project(state, machine_id, &project_id).await {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the project is on `machine_id`, running or not: its daemon lists
/// it, or one of its tabs belongs there. A project whose tabs cannot be read
/// may be.
async fn hosts_project(state: &AppState, machine_id: Uuid, project_id: &str) -> bool {
    if state
        .sessions
        .machine_hosts_project(&machine_id, project_id)
    {
        return true;
    }
    if let TabOwners::Known(owners) =
        crate::open_state::project_tab_owners(state, project_id, None).await
    {
        if owners
            .iter()
            .any(|owner| owner.machine_id == Some(machine_id))
        {
            return true;
        }
    }
    for session_id in state.sessions.project_session_ids(project_id) {
        if state.storage.load_pane_roster(&session_id).await.is_err() {
            return true;
        }
    }
    false
}

/// Ask `machine_id` to sign out each login, and cancel each sign-in, of a
/// person who lost access to it: of anyone, or of one of `people`. For anyone,
/// a sign-in that this server passed on for nobody is cancelled too: nobody
/// can be shown its code, and it keeps the person who may have started it
/// before the server restarted from starting again. While the machine is
/// offline nothing can be asked; its first report after it registers comes
/// here again. A database error changes nothing.
async fn end_lost_logins(state: &AppState, machine_id: Uuid, people: Option<&[Uuid]>) {
    let Some(machine) = state.sessions.codex_machine(&machine_id) else {
        return;
    };
    // A daemon that cannot use its instances can end none either. The next
    // list it sends comes here again.
    let usable = |reason: &Option<String>| machine.online && reason.is_none();
    let report = machine
        .report
        .filter(|report| usable(&report.unavailable_reason));
    let Some(report) = report else {
        return;
    };
    let logins = state
        .sessions
        .codex_logins(&machine_id)
        .into_iter()
        .map(|login| {
            let origin = CodexRequestOrigin::AccessEnded {
                person: login.person,
                known: login.believed,
            };
            (
                login.instance_id,
                login.person,
                CodexLoginEnd::SignOut,
                origin,
            )
        });
    let sign_ins = report.instances.iter().filter_map(|instance| {
        let person = instance.pending.as_ref()?.requested_by;
        let origin = if person == NOBODY {
            CodexRequestOrigin::NotAsked
        } else {
            CodexRequestOrigin::AccessEnded {
                person,
                known: true,
            }
        };
        let end = CodexLoginEnd::CancelSignIn;
        Some((instance.instance_id.clone(), person, end, origin))
    });
    let mut lost: HashMap<Uuid, bool> = HashMap::from([(NOBODY, true)]);
    for (instance_id, person, end, origin) in logins.chain(sign_ins) {
        if people.is_some_and(|people| !people.contains(&person)) {
            continue;
        }
        let has_lost = match lost.get(&person) {
            Some(lost) => *lost,
            None => {
                let has_lost = match keeps_login(state, person, machine_id, machine.owner).await {
                    Ok(keeps) => !keeps,
                    Err(error) => {
                        tracing::warn!(%machine_id, user_id = %person, %error, "could not check the access behind a Codex login");
                        false
                    }
                };
                lost.insert(person, has_lost);
                has_lost
            }
        };
        if !has_lost
            || !state
                .sessions
                .claim_codex_login_end(machine_id, &instance_id, person, end)
        {
            continue;
        }
        let action = match end {
            CodexLoginEnd::SignOut => CodexInstanceAction::SignOut {
                instance_id: instance_id.clone(),
            },
            CodexLoginEnd::CancelSignIn => CodexInstanceAction::CancelSignIn {
                instance_id: instance_id.clone(),
            },
        };
        if person == NOBODY {
            tracing::info!(%machine_id, %instance_id, "cancelling a Codex sign-in that was not asked for here");
        } else {
            tracing::info!(%machine_id, %instance_id, user_id = %person, "ending the Codex login of a person who lost access");
        }
        if state
            .sessions
            .send_codex_command(machine_id, machine.owner, origin, action)
            .is_none()
        {
            state
                .sessions
                .release_codex_login_end(&machine_id, &instance_id, person, end);
        }
    }
}

/// The access of `people` may have changed: a share, a membership, a machine
/// allowlist, an account's status or a project's owner. Their logins on
/// machines they can no longer use are signed out, and their viewers are
/// shown what they may see now. Call it after the change is committed.
pub(crate) async fn access_changed(state: &AppState, people: &[Uuid]) {
    if people.is_empty() {
        return;
    }
    for machine_id in state.sessions.codex_machine_ids() {
        end_lost_logins(state, machine_id, Some(people)).await;
        // The owner's own account changed, so this machine did for everyone.
        if state
            .sessions
            .daemon_owner(&machine_id)
            .is_some_and(|owner| people.contains(&owner))
        {
            machine_changed(state, machine_id).await;
        }
    }
    let viewers: Vec<(Uuid, Uuid)> = state
        .sessions
        .codex_viewers()
        .into_iter()
        .filter(|(_, user_id)| people.contains(user_id))
        .collect();
    if !viewers.is_empty() {
        show_every_machine(state, &viewers).await;
    }
}

/// [`access_changed`] for one account id as routes carry it.
pub(crate) async fn user_access_changed(state: &AppState, user_id: &str) {
    if let Ok(user_id) = Uuid::parse_str(user_id) {
        access_changed(state, &[user_id]).await;
    }
}

/// [`access_changed`] for everyone with a role in `project_id`. A project's
/// owner decides whose machines a role in it reaches, so a new owner changes
/// that for every member; the owner before stays as a member.
pub(crate) async fn project_access_changed(state: &AppState, project_id: &str) {
    let mut people: HashSet<Uuid> = HashSet::new();
    match state.db.get_project(project_id).await {
        Ok(project) => {
            people.extend(project.and_then(|project| Uuid::parse_str(&project.owner_user_id).ok()))
        }
        Err(error) => tracing::warn!(%project_id, %error, "could not read a project's owner"),
    }
    match state.db.list_project_members(project_id).await {
        Ok(members) => people.extend(
            members
                .iter()
                .filter_map(|member| Uuid::parse_str(&member.user_id).ok()),
        ),
        Err(error) => tracing::warn!(%project_id, %error, "could not read a project's members"),
    }
    let people: Vec<Uuid> = people.into_iter().collect();
    access_changed(state, &people).await;
}

// ---------------------------------------------------------------------------
// Tabs on an instance (design Decision 2)
// ---------------------------------------------------------------------------

/// Fill in the provider limit of each tab in `panes` that runs on a named
/// instance, from that instance's own report, if `user_id` may see the
/// instance. Otherwise there is none: a limit says something about somebody's
/// account, and the machine's own login is not the one the tab spends.
pub(crate) async fn fill_tab_limits(
    state: &AppState,
    user_id: Uuid,
    session_id: Uuid,
    panes: &mut [shared::MobilePaneSummary],
) {
    let mut seen: HashMap<Uuid, bool> = HashMap::new();
    for pane in panes {
        let Some(instance_id) = pane
            .codex_instance
            .as_deref()
            .filter(|_| pane.provider == shared::Provider::Codex)
        else {
            continue;
        };
        // As for every other tab: none while its machine is not running it.
        let PaneOwner::Instance(running) = state.sessions.pane_owner(&session_id, pane.pane_id)
        else {
            continue;
        };
        let Some(machine_id) = running.machine_id else {
            continue;
        };
        let may_see = match seen.get(&machine_id) {
            Some(may_see) => *may_see,
            None => {
                let access = codex_access(state, user_id, machine_id, Some(session_id)).await;
                seen.insert(machine_id, may_see(access));
                may_see(access)
            }
        };
        if !may_see {
            continue;
        }
        let report = state
            .sessions
            .codex_machine(&machine_id)
            .and_then(|machine| machine.report);
        pane.usage_limited = report
            .iter()
            .flat_map(|report| &report.instances)
            .find(|instance| instance.instance_id == instance_id)
            .filter(|instance| instance.state == CodexSignInState::SignedIn)
            .and_then(|instance| instance.limits.as_ref()?.usage_limited.clone())
            .filter(|limited| limited.applies_to_model(pane.model.as_deref()));
    }
}

enum TabInstance {
    SignedIn,
    SignedOut,
    Gone,
}

/// What `machine_id` last reported about `instance_id`, or why that is not
/// known.
fn reported_instance(
    state: &AppState,
    machine_id: Option<Uuid>,
    instance_id: &str,
) -> Result<TabInstance, String> {
    let report = machine_id
        .and_then(|machine_id| state.sessions.codex_machine(&machine_id))
        .and_then(|machine| machine.report);
    let Some(report) = report else {
        let host = machine_id.map_or_else(
            || "That machine".to_string(),
            |machine_id| machine_label(state, machine_id),
        );
        return Err(not_reported(&host));
    };
    Ok(report
        .instances
        .iter()
        .find(|instance| instance.instance_id == instance_id)
        .map_or(TabInstance::Gone, |instance| match instance.state {
            CodexSignInState::SignedIn => TabInstance::SignedIn,
            CodexSignInState::SignedOut | CodexSignInState::Unknown => TabInstance::SignedOut,
        }))
}

/// Why a new tab must not be created on `instance_id` of `machine_id`. Who
/// may open a tab there was checked by the caller. `supported` is whether the
/// CLI that will run it knows instances: an older one ignores the field and
/// would run the tab on the machine owner's login.
pub(crate) fn new_tab_refusal(
    state: &AppState,
    machine_id: Option<Uuid>,
    supported: bool,
    provider: shared::Provider,
    kind: shared::PaneKind,
    instance_id: &str,
) -> Result<(), String> {
    if provider != shared::Provider::Codex || kind != shared::PaneKind::Terminal {
        return Err("Only a Codex tab can use a Codex login.".into());
    }
    if !supported {
        let host = machine_id.map_or_else(
            || "That machine".to_string(),
            |machine_id| machine_label(state, machine_id),
        );
        return Err(older_apas(&host));
    }
    match reported_instance(state, machine_id, instance_id)? {
        TabInstance::SignedIn => Ok(()),
        TabInstance::SignedOut => {
            Err("This Codex login is signed out. Sign in to it, then open the tab.".into())
        }
        TabInstance::Gone => Err("This Codex login no longer exists on this machine.".into()),
    }
}

/// Why the agent of an existing tab on a named instance cannot be started
/// again, if it cannot. A tab on Default is not affected.
pub(crate) fn tab_reboot_refusal(
    state: &AppState,
    machine_id: Option<Uuid>,
    pane: &shared::PaneConfig,
) -> Option<String> {
    let instance_id = pane
        .codex_instance
        .as_deref()
        .filter(|_| pane.provider == shared::Provider::Codex)?;
    match reported_instance(state, machine_id, instance_id) {
        Err(reason) => Some(reason),
        Ok(TabInstance::SignedIn) => None,
        Ok(TabInstance::SignedOut) => Some(TAB_SIGNED_OUT.to_string()),
        Ok(TabInstance::Gone) => Some(TAB_INSTANCE_GONE.to_string()),
    }
}

#[cfg(test)]
mod tests;
