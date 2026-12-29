//! Machines' named Codex instances, as the session manager holds them: each
//! machine's last report, the requests waiting for its daemon's answer, and
//! which viewers were shown a machine's list. The wire contract is
//! `shared::codex_instances`; who may see and do what is decided in
//! `crate::codex_instances`, and nothing here checks it.
//!
//! Everything is in memory only. A report can hold a one-time code, a name
//! and an email, so no type here has a `Debug` that prints one, and log lines
//! carry ids alone.
//!
//! **A viewer chooses its request ids, so they never reach a daemon.** A
//! daemon answers a repeated id with its first answer. Two people who picked
//! the same id would be told each other's result. Every command goes out
//! under an id made here, which leads back to one connection and the id it
//! used.

use super::SessionManager;
use dashmap::DashMap;
use shared::{
    CodexInstanceAction, CodexInstanceCommand, CodexInstancesView, CodexMachineReport,
    CodexSignInState, ServerToDaemon, ServerToWeb, CODEX_INSTANCES_CAPABILITY,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, OwnedMutexGuard};
use uuid::Uuid;

/// How long a login that lost its person is left alone after the machine was
/// asked to end it. A daemon reports after every change, so asking again at
/// each report would repeat a sign-out that is still running, and would loop
/// on one that fails.
const ENDED_LOGIN_RETRY: Duration = Duration::from_secs(600);

/// How long a command is remembered. Its requester is told much sooner that it
/// is not confirmed, but an answer that comes late is still recorded in the
/// audit history.
const LATE_ANSWER_LIMIT: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct CodexInstancesRuntime {
    machines: DashMap<Uuid, CodexMachine>,
    /// Commands sent to a daemon, by the id made for each.
    requests: DashMap<String, CodexRequest>,
    /// The machines each web connection was last told it may see.
    shown: DashMap<Uuid, HashSet<Uuid>>,
    /// Held while a machine's views are computed and queued.
    view_gates: DashMap<Uuid, Arc<tokio::sync::Mutex<()>>>,
}

#[derive(Default)]
struct CodexMachine {
    /// Whether its daemon advertised the capability when it last registered.
    /// Kept while it is away, when `daemon_capabilities` has nothing.
    supported: bool,
    /// The last report, and the account of the daemon that made it. `None` is
    /// unknown, not an empty list. A daemon says itself which machine it is,
    /// so a report counts only while that account owns the machine: another
    /// one must not be shown its names.
    report: Option<(Uuid, Arc<CodexMachineReport>)>,
    /// What the machine was asked to end because its person lost access, by
    /// instance, person and kind.
    ending: HashMap<(String, Uuid, CodexLoginEnd), Instant>,
}

/// What ends when a person loses access. Kept apart, because a sign-in can
/// complete before its cancellation arrives, and the login it leaves must
/// then be signed out at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CodexLoginEnd {
    SignOut,
    CancelSignIn,
}

/// What the server knows of one machine's instances right now.
#[derive(Clone)]
pub(crate) struct CodexMachineState {
    pub(crate) owner: Uuid,
    pub(crate) online: bool,
    pub(crate) supported: bool,
    pub(crate) report: Option<Arc<CodexMachineReport>>,
}

/// The connection that asked, and the id it chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodexRequester {
    pub(crate) connection_id: Uuid,
    pub(crate) user_id: Uuid,
    pub(crate) request_id: String,
}

/// Why a command is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CodexRequestOrigin {
    Person(CodexRequester),
    /// The server ends the login of `person`, who lost access.
    AccessEnded {
        person: Uuid,
    },
}

/// A command sent to a daemon, kept until it is answered.
pub(crate) struct CodexRequest {
    pub(crate) machine_id: Uuid,
    /// The machine's owner when it was sent, whose cluster the audit row is
    /// for.
    pub(crate) owner: Uuid,
    pub(crate) origin: CodexRequestOrigin,
    pub(crate) action: CodexInstanceAction,
    /// The requester was told that it is not confirmed. Its answer is then
    /// only recorded.
    given_up: bool,
    sent: Instant,
}

/// What became of a view queued for a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CodexViewDelivery {
    Queued,
    /// The connection's queue is full. It was told nothing.
    Full,
    Gone,
}

impl SessionManager {
    /// What is known of `machine_id`'s instances. `None` for a machine no
    /// daemon has registered since the server started.
    pub(crate) fn codex_machine(&self, machine_id: &Uuid) -> Option<CodexMachineState> {
        let owner = self.daemon_owner(machine_id)?;
        let (supported, report) = self
            .codex_instances
            .machines
            .get(machine_id)
            .map(|machine| {
                let report = machine
                    .report
                    .as_ref()
                    .filter(|(account, _)| *account == owner)
                    .map(|(_, report)| report.clone());
                (machine.supported, report)
            })
            .unwrap_or_default();
        Some(CodexMachineState {
            owner,
            online: self.is_daemon_connected(machine_id),
            supported,
            report,
        })
    }

    /// Every machine a daemon has registered since the server started.
    pub(crate) fn codex_machine_ids(&self) -> Vec<Uuid> {
        self.daemon_users.iter().map(|entry| *entry.key()).collect()
    }

    /// Remember what a registered daemon advertised. An older one, on a
    /// machine that was rolled back, does not know the instances that a newer
    /// one reported, so that report is dropped.
    pub(super) fn set_codex_support(&self, machine_id: Uuid, supported: bool) {
        let mut machine = self.codex_instances.machines.entry(machine_id).or_default();
        machine.supported = supported;
        if !supported {
            machine.report = None;
        }
    }

    /// A daemon registers for `machine_id`, replacing any connection before
    /// it. The last report is kept, so that a short disconnect does not empty
    /// the list. The daemon reports again right after registering.
    pub(super) fn codex_daemon_registering(&self, machine_id: &Uuid) {
        self.give_up_codex_requests(machine_id);
        if let Some(mut machine) = self.codex_instances.machines.get_mut(machine_id) {
            machine.ending.clear();
        }
    }

    /// Answer everything that waited for `machine_id`'s daemon: its
    /// connection closed, so no answer comes.
    pub(super) fn give_up_codex_requests(&self, machine_id: &Uuid) {
        let waiting: Vec<String> = self
            .codex_instances
            .requests
            .iter()
            .filter(|entry| entry.machine_id == *machine_id)
            .map(|entry| entry.key().clone())
            .collect();
        for id in waiting {
            if let Some((_, request)) = self.codex_instances.requests.remove(&id) {
                self.tell_codex_request_unconfirmed(&request);
            }
        }
    }

    /// Keep what `machine_id`'s daemon reported on the connection of
    /// `account`, and return the report of the same account it replaces.
    pub(crate) fn store_codex_report(
        &self,
        machine_id: Uuid,
        account: Uuid,
        report: CodexMachineReport,
    ) -> Option<Arc<CodexMachineReport>> {
        let mut machine = self.codex_instances.machines.entry(machine_id).or_default();
        // A login or sign-in that is gone has ended. If the same person signs
        // in again later, that login is looked at afresh.
        machine.ending.retain(|(instance_id, person, end), _| {
            report.instances.iter().any(|instance| {
                instance.instance_id == *instance_id
                    && match end {
                        CodexLoginEnd::SignOut => {
                            instance.state != CodexSignInState::SignedOut
                                && instance.signed_in_by == Some(*person)
                        }
                        CodexLoginEnd::CancelSignIn => instance
                            .pending
                            .as_ref()
                            .is_some_and(|pending| pending.requested_by == *person),
                    }
            })
        });
        machine
            .report
            .replace((account, Arc::new(report)))
            .filter(|(before, _)| *before == account)
            .map(|(_, report)| report)
    }

    /// Whether to ask `machine_id` now to end `person`'s login or sign-in on
    /// `instance_id`. True once, and again only after
    /// [`ENDED_LOGIN_RETRY`] or a new registration.
    pub(crate) fn claim_codex_login_end(
        &self,
        machine_id: Uuid,
        instance_id: &str,
        person: Uuid,
        end: CodexLoginEnd,
    ) -> bool {
        let mut machine = self.codex_instances.machines.entry(machine_id).or_default();
        let key = (instance_id.to_string(), person, end);
        if machine
            .ending
            .get(&key)
            .is_some_and(|asked| asked.elapsed() < ENDED_LOGIN_RETRY)
        {
            return false;
        }
        machine.ending.insert(key, Instant::now());
        true
    }

    /// The command was not sent after all.
    pub(crate) fn release_codex_login_end(
        &self,
        machine_id: &Uuid,
        instance_id: &str,
        person: Uuid,
        end: CodexLoginEnd,
    ) {
        if let Some(mut machine) = self.codex_instances.machines.get_mut(machine_id) {
            machine
                .ending
                .remove(&(instance_id.to_string(), person, end));
        }
    }

    /// Send a decided command to `machine_id`'s daemon. `Some` is the id its
    /// answer will carry; `None` means that nothing was sent. The frame is
    /// queued without waiting, because the daemon's own connection task sends
    /// some of these and could not drain the queue meanwhile.
    pub(crate) fn send_codex_command(
        &self,
        machine_id: Uuid,
        owner: Uuid,
        origin: CodexRequestOrigin,
        action: CodexInstanceAction,
    ) -> Option<String> {
        if !self.daemon_supports_capability(&machine_id, CODEX_INSTANCES_CAPABILITY) {
            return None;
        }
        let sender = self
            .daemon_senders
            .get(&machine_id)
            .map(|sender| sender.clone())?;
        self.codex_instances
            .requests
            .retain(|_, request| request.sent.elapsed() < LATE_ANSWER_LIMIT);
        let id = Uuid::new_v4().to_string();
        let requested_by = match &origin {
            CodexRequestOrigin::Person(requester) => Some(requester.user_id),
            CodexRequestOrigin::AccessEnded { .. } => None,
        };
        // Kept before the frame goes out, so the answer finds it.
        self.codex_instances.requests.insert(
            id.clone(),
            CodexRequest {
                machine_id,
                owner,
                origin,
                action: action.clone(),
                given_up: false,
                sent: Instant::now(),
            },
        );
        let frame = ServerToDaemon::CodexInstance {
            command: Box::new(CodexInstanceCommand {
                request_id: id.clone(),
                requested_by,
                action,
            }),
        };
        if sender.try_send(frame).is_err() {
            self.codex_instances.requests.remove(&id);
            return None;
        }
        Some(id)
    }

    /// The request `machine_id`'s daemon answered, and the requester still
    /// waiting for it, if any. Only the machine a command was sent to can
    /// answer it, and only once.
    pub(crate) fn take_codex_request(
        &self,
        machine_id: &Uuid,
        id: &str,
    ) -> Option<(CodexRequest, Option<CodexRequester>)> {
        let (_, request) = self
            .codex_instances
            .requests
            .remove_if(id, |_, request| request.machine_id == *machine_id)?;
        let waiting = match &request.origin {
            CodexRequestOrigin::Person(requester) if !request.given_up => Some(requester.clone()),
            _ => None,
        };
        Some((request, waiting))
    }

    /// The requester has waited long enough. The request stays known for a
    /// while, so that a late answer is still recorded.
    pub(crate) fn give_up_codex_request(&self, id: &str) {
        let told = {
            let Some(mut request) = self.codex_instances.requests.get_mut(id) else {
                return;
            };
            if std::mem::replace(&mut request.given_up, true) {
                return;
            }
            self.unconfirmed_codex_answer(&request)
        };
        if let Some((requester, frame)) = told {
            self.answer_codex_requester(&requester, frame);
        }
    }

    fn tell_codex_request_unconfirmed(&self, request: &CodexRequest) {
        if request.given_up {
            return;
        }
        if let Some((requester, frame)) = self.unconfirmed_codex_answer(request) {
            self.answer_codex_requester(&requester, frame);
        }
    }

    fn unconfirmed_codex_answer(
        &self,
        request: &CodexRequest,
    ) -> Option<(CodexRequester, ServerToWeb)> {
        let CodexRequestOrigin::Person(requester) = &request.origin else {
            return None;
        };
        let host = self
            .machine_hostname(&request.machine_id)
            .map(|host| host.trim().to_string())
            .filter(|host| !host.is_empty())
            .unwrap_or_else(|| "That machine".to_string());
        Some((
            requester.clone(),
            ServerToWeb::CodexInstanceReceipt {
                machine_id: request.machine_id,
                request_id: requester.request_id.clone(),
                accepted: false,
                reason: Some(format!(
                    "{host} did not confirm the change. Check the list before trying again."
                )),
                instance_id: None,
            },
        ))
    }

    /// Answer a request on the connection it came from, and only while that
    /// connection still belongs to the person who sent it. Never waits.
    pub(crate) fn answer_codex_requester(&self, requester: &CodexRequester, frame: ServerToWeb) {
        if self.get_web_user(&requester.connection_id) != Some(requester.user_id) {
            return;
        }
        let Some(sender) = self
            .web_senders
            .get(&requester.connection_id)
            .map(|sender| sender.clone())
        else {
            return;
        };
        if let Err(mpsc::error::TrySendError::Full(frame)) = sender.try_send(frame) {
            // A request is answered once, so its answer is not dropped for a
            // moment's backlog as a broadcast is.
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(5), sender.send(frame)).await;
            });
        }
    }

    /// Held while one machine's views are computed and queued. A view
    /// computed before someone's access ended is then queued before the frame
    /// that clears it, never after.
    pub(crate) async fn codex_view_guard(&self, machine_id: Uuid) -> OwnedMutexGuard<()> {
        let gate = self
            .codex_instances
            .view_gates
            .entry(machine_id)
            .or_default()
            .clone();
        gate.lock_owned().await
    }

    /// The signed-in web connections that negotiated Codex instances, with
    /// their accounts. No other connection is sent these frames: an older
    /// native build drops its socket on one.
    pub(crate) fn codex_viewers(&self) -> Vec<(Uuid, Uuid)> {
        self.web_users
            .iter()
            .map(|entry| (*entry.key(), *entry.value()))
            .collect::<Vec<_>>()
            .into_iter()
            .filter(|(connection_id, _)| {
                self.web_supports_capability(connection_id, CODEX_INSTANCES_CAPABILITY)
            })
            .collect()
    }

    /// The machines `connection_id` was last told it may see.
    pub(crate) fn codex_machines_shown_to(&self, connection_id: &Uuid) -> Vec<Uuid> {
        self.codex_instances
            .shown
            .get(connection_id)
            .map(|shown| shown.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Queue one machine's view for one connection. The caller holds the
    /// machine's [`Self::codex_view_guard`]. A view that takes access away is
    /// queued only for a connection that was shown the machine, and that is
    /// forgotten only once the frame is queued.
    pub(crate) fn queue_codex_view(
        &self,
        connection_id: Uuid,
        machine_id: Uuid,
        view: CodexInstancesView,
    ) -> CodexViewDelivery {
        let accessible = view.accessible;
        let was_shown = self
            .codex_instances
            .shown
            .get(&connection_id)
            .is_some_and(|shown| shown.contains(&machine_id));
        if !accessible && !was_shown {
            return CodexViewDelivery::Queued;
        }
        let Some(sender) = self
            .web_senders
            .get(&connection_id)
            .map(|sender| sender.clone())
        else {
            self.codex_instances.shown.remove(&connection_id);
            return CodexViewDelivery::Gone;
        };
        match sender.try_send(ServerToWeb::CodexInstances {
            machine_id,
            view: Box::new(view),
        }) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => return CodexViewDelivery::Full,
            Err(mpsc::error::TrySendError::Closed(_)) => return CodexViewDelivery::Gone,
        }
        if accessible {
            self.codex_instances
                .shown
                .entry(connection_id)
                .or_default()
                .insert(machine_id);
            // The connection may have closed between the send and this entry.
            if !self.is_web_connected(&connection_id) {
                self.codex_instances.shown.remove(&connection_id);
            }
        } else if let Some(mut shown) = self.codex_instances.shown.get_mut(&connection_id) {
            shown.remove(&machine_id);
        }
        CodexViewDelivery::Queued
    }

    pub(super) fn forget_codex_viewer(&self, connection_id: &Uuid) {
        self.codex_instances.shown.remove(connection_id);
    }

    /// The sessions `connection_id` is attached to.
    pub(crate) fn sessions_viewed_by(&self, connection_id: &Uuid) -> Vec<Uuid> {
        self.sessions
            .iter()
            .filter(|session| session.web_connection_ids.contains(connection_id))
            .map(|session| *session.key())
            .collect()
    }

    /// The projects in `machine_id`'s inventory.
    pub(crate) fn projects_listed_by(&self, machine_id: &Uuid) -> HashSet<String> {
        self.machine_projects
            .get(machine_id)
            .map(|projects| {
                projects
                    .iter()
                    .map(|project| project.project_id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Whether `machine_id` runs an instance of the session or its daemon
    /// lists the session's project.
    pub(crate) fn machine_has_project(
        &self,
        machine_id: &Uuid,
        session_id: &Uuid,
        project_id: &str,
    ) -> bool {
        self.instance_on_machine(session_id, machine_id).is_some()
            || self
                .machine_projects
                .get(machine_id)
                .is_some_and(|projects| {
                    projects
                        .iter()
                        .any(|project| project.project_id == project_id)
                })
    }
}
