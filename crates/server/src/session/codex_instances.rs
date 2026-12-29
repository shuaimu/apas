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

use super::codex_people::{CodexLogin, CodexPeople};
use super::SessionManager;
use dashmap::DashMap;
use shared::{
    CodexInstanceAction, CodexInstanceCommand, CodexInstancesView, CodexMachineReport,
    MachineProjectInfo, ServerToDaemon, ServerToWeb, CODEX_INSTANCES_CAPABILITY,
};
use std::collections::{hash_map::Entry, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, OwnedMutexGuard};
use uuid::Uuid;

/// How long a login that lost its person is left alone after the machine was
/// asked to end it. A daemon reports after every change, so asking again at
/// each report would repeat a sign-out that is still running, and would loop
/// on one that fails.
const ENDED_LOGIN_RETRY: Duration = Duration::from_secs(600);

/// How long a project still counts as hosted on a machine whose daemon stopped
/// listing it. A daemon that could not read its registry for a moment lists
/// too little, and nobody may be signed out for that.
const PROJECT_GONE_AFTER: Duration = Duration::from_secs(3600);

/// The most such projects kept for a machine. No real one has as many, and a
/// daemon that lists others each time must not fill the server's memory.
const UNLISTED_PROJECTS_MAX: usize = 1000;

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
    /// It names only people the server knows to be behind a sign-in.
    report: Option<(Uuid, Arc<CodexMachineReport>)>,
    people: CodexPeople,
    /// What the machine was asked to end because its person lost access, by
    /// instance, person and kind.
    ending: HashMap<(String, Uuid, CodexLoginEnd), EndAsked>,
    /// Since when its daemon does not list a project that it listed before.
    unlisted: HashMap<String, Instant>,
}

struct EndAsked {
    at: Instant,
    /// The machine answered that there is nothing left to end.
    done: bool,
    /// The audit history has it. A login that cannot be removed is asked for
    /// again and again.
    recorded: bool,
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
    /// The server ends the login or the sign-in of `person`, who lost access.
    /// Not `known`: the machine names them, and the server does not know that
    /// it was them.
    AccessEnded {
        person: Uuid,
        known: bool,
    },
    /// The server cancels a sign-in it passed on for nobody.
    NotAsked,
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
    /// one reported, so that report is dropped. Who signed in stays known:
    /// the logins are still there when the machine is updated again, and a
    /// daemon must not get a second first list by leaving the capability out.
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

    /// The people `report` names who are believed only if they have access to
    /// the machine now. [`Self::store_codex_report`] takes the answers.
    pub(crate) fn codex_people_to_check(
        &self,
        machine_id: &Uuid,
        account: Uuid,
        report: &CodexMachineReport,
    ) -> Vec<Uuid> {
        self.codex_instances
            .machines
            .get(machine_id)
            .map(|machine| machine.people.to_check(account, report))
            .unwrap_or_default()
    }

    /// Keep what `machine_id`'s daemon reported on the connection of
    /// `account`, without the people the server does not know to be there.
    /// Returns each sign-in this report completed, once.
    ///
    /// A daemon that cannot use its instances, as while its directory is not
    /// in order, says nothing about the logins there. Its report is shown, and
    /// changes nothing that is known of them.
    pub(crate) fn store_codex_report(
        &self,
        machine_id: Uuid,
        account: Uuid,
        mut report: CodexMachineReport,
        access: &HashMap<Uuid, bool>,
    ) -> Vec<(String, Uuid)> {
        let mut machine = self.codex_instances.machines.entry(machine_id).or_default();
        let machine = &mut *machine;
        let previous = machine
            .report
            .take()
            .filter(|(before, _)| *before == account);
        let usable = report.unavailable_reason.is_none();
        let known = (!usable).then(|| machine.people.clone());
        let completed = machine.people.settle(
            account,
            &mut report,
            previous.as_ref().map(|(_, report)| &**report),
            access,
        );
        if let Some(known) = known {
            machine.people = known;
            machine.report = Some((account, Arc::new(report)));
            return Vec::new();
        }
        // A login or sign-in that is gone has ended. If the same person signs
        // in again later, that login is looked at afresh.
        let people = &machine.people;
        machine
            .ending
            .retain(|(instance_id, person, end), _| match end {
                CodexLoginEnd::SignOut => people.has_login(instance_id, *person),
                CodexLoginEnd::CancelSignIn => report.instances.iter().any(|instance| {
                    instance.instance_id == *instance_id
                        && instance
                            .pending
                            .as_ref()
                            .is_some_and(|pending| pending.requested_by == *person)
                }),
            });
        machine.report = Some((account, Arc::new(report)));
        completed
    }

    /// Whose logins `machine_id` said it has in its last list.
    pub(crate) fn codex_logins(&self, machine_id: &Uuid) -> Vec<CodexLogin> {
        self.codex_instances
            .machines
            .get(machine_id)
            .map(|machine| machine.people.logins().collect())
            .unwrap_or_default()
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
        match machine.ending.entry(key) {
            Entry::Occupied(mut asked) => {
                let asked = asked.get_mut();
                if asked.done || asked.at.elapsed() < ENDED_LOGIN_RETRY {
                    return false;
                }
                asked.at = Instant::now();
            }
            Entry::Vacant(entry) => {
                entry.insert(EndAsked {
                    at: Instant::now(),
                    done: false,
                    recorded: false,
                });
            }
        }
        true
    }

    /// The machine answered that `person` has nothing left on `instance_id`
    /// to end. It is not asked again, whatever it reports, until a report
    /// without it or a new registration.
    pub(crate) fn codex_login_ended(
        &self,
        machine_id: &Uuid,
        instance_id: &str,
        person: Uuid,
        end: CodexLoginEnd,
    ) {
        if let Some(mut machine) = self.codex_instances.machines.get_mut(machine_id) {
            let key = (instance_id.to_string(), person, end);
            if let Some(asked) = machine.ending.get_mut(&key) {
                asked.done = true;
            }
        }
    }

    /// Whether the audit history still needs a row for this automatic
    /// sign-out. True once for each login.
    pub(crate) fn record_codex_sign_out(
        &self,
        machine_id: &Uuid,
        instance_id: &str,
        person: Uuid,
    ) -> bool {
        self.codex_instances
            .machines
            .get_mut(machine_id)
            .and_then(|mut machine| {
                let key = (instance_id.to_string(), person, CodexLoginEnd::SignOut);
                let asked = machine.ending.get_mut(&key)?;
                Some(!std::mem::replace(&mut asked.recorded, true))
            })
            .unwrap_or(true)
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
            CodexRequestOrigin::AccessEnded { .. } | CodexRequestOrigin::NotAsked => None,
        };
        // Both kept before the frame goes out, so what follows finds them.
        if let Some(person) = requested_by {
            self.codex_instances
                .machines
                .entry(machine_id)
                .or_default()
                .people
                .asked(&id, owner, person, &action);
        }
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
            self.codex_request_answered(&machine_id, &id, false);
            return None;
        }
        Some(id)
    }

    fn codex_request_answered(&self, machine_id: &Uuid, id: &str, accepted: bool) {
        if let Some(mut machine) = self.codex_instances.machines.get_mut(machine_id) {
            machine.people.answered(id, accepted);
        }
    }

    /// The request `machine_id`'s daemon answered, and the requester still
    /// waiting for it, if any. Only the machine a command was sent to can
    /// answer it, and only once.
    pub(crate) fn take_codex_request(
        &self,
        machine_id: &Uuid,
        id: &str,
        accepted: bool,
    ) -> Option<(CodexRequest, Option<CodexRequester>)> {
        let (_, request) = self
            .codex_instances
            .requests
            .remove_if(id, |_, request| request.machine_id == *machine_id)?;
        self.codex_request_answered(machine_id, id, accepted);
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

    /// As if `time` had passed since everything that is remembered of
    /// `machine_id`.
    #[cfg(test)]
    pub(crate) fn let_codex_time_pass(&self, machine_id: &Uuid, time: Duration) {
        let mut machine = self
            .codex_instances
            .machines
            .get_mut(machine_id)
            .expect("the machine is known");
        machine.people.let_time_pass(time);
        for asked in machine.ending.values_mut() {
            asked.at -= time;
        }
        for since in machine.unlisted.values_mut() {
            *since -= time;
        }
    }

    /// `machine_id`'s daemon sent its inventory, which replaced `before`.
    pub(super) fn codex_projects_listed(
        &self,
        machine_id: &Uuid,
        before: Option<&[MachineProjectInfo]>,
    ) {
        let listed = self.projects_listed_by(machine_id);
        let mut machine = self
            .codex_instances
            .machines
            .entry(*machine_id)
            .or_default();
        machine.unlisted.retain(|project_id, since| {
            !listed.contains(project_id) && since.elapsed() < PROJECT_GONE_AFTER
        });
        for project in before.into_iter().flatten() {
            if !listed.contains(&project.project_id)
                && machine.unlisted.len() < UNLISTED_PROJECTS_MAX
            {
                machine
                    .unlisted
                    .insert(project.project_id.clone(), Instant::now());
            }
        }
    }

    /// Whether `machine_id` runs the project or its daemon lists it, or did
    /// within [`PROJECT_GONE_AFTER`]. A project that is only stopped is
    /// listed.
    pub(crate) fn machine_hosts_project(&self, machine_id: &Uuid, project_id: &str) -> bool {
        self.project_session_ids(project_id)
            .iter()
            .any(|session_id| self.machine_has_project(machine_id, session_id, project_id))
            || self
                .codex_instances
                .machines
                .get(machine_id)
                .and_then(|machine| machine.unlisted.get(project_id).copied())
                .is_some_and(|since| since.elapsed() < PROJECT_GONE_AFTER)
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
