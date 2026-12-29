//! Whom the server believes to be behind a machine's Codex sign-ins.
//!
//! A daemon's report names an APAS account for each sign-in under way, each
//! login and each failure. Any account can run a changed daemon, and can add
//! anyone to its cluster by email. If a report were believed, such a daemon
//! could show a person a code of its own as a sign-in they had started, and
//! would hold their login once they typed it at OpenAI. So a sign-in or a
//! failure is somebody's only while this server passed on that person's own
//! request, and what it did not see is nobody's.
//!
//! What a report claims is still enough to end a login
//! ([`CodexPeople::logins`]). That harms nobody but the machine that made the
//! claim.

use shared::{CodexInstanceAction, CodexMachineReport, CodexSignInState, CODEX_INSTANCES_MAX};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Stands in a report for a person the server does not know. No account has
/// this id.
pub(crate) const NOBODY: Uuid = Uuid::nil();

/// How long after a request its sign-in may be under way. A daemon ends one
/// after 16 minutes: one to get a code, and the 15 that the code is valid.
const REQUEST_LIMIT: Duration = Duration::from_secs(20 * 60);

/// A login as its machine names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodexLogin {
    pub(crate) instance_id: String,
    pub(crate) person: Uuid,
    /// The server knows that it is this person's. Only then are they named to
    /// anyone.
    pub(crate) believed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    SignIn,
    SignOut,
    Delete,
    /// A sign-in that was under way in the first list, as after a server
    /// restart. Nobody is shown its code or its failure, and it is cancelled.
    /// It can complete before the machine hears of that, and then the login is
    /// its person's as it would have been in that list.
    SignInBefore,
}

/// A request that was passed on to the daemon of `account` and has not ended
/// as far as is known. Only the kinds whose failure a daemon reports later.
#[derive(Clone)]
struct Request {
    id: String,
    account: Uuid,
    instance_id: String,
    person: Uuid,
    asked: Asked,
    /// The daemon accepted it or reported it under way. It sends its answer
    /// before any report made after it, so a later report that does not show
    /// the sign-in says that it ended.
    started: bool,
    sent: Instant,
}

impl Request {
    fn is_by(&self, person: Uuid, instance_id: &str) -> bool {
        self.person == person && self.instance_id == instance_id
    }
}

#[derive(Clone)]
struct Login {
    person: Uuid,
    /// `None` while it is not decided, because the database could not be read.
    believed: Option<bool>,
}

/// What one machine's people are known to have done. In memory only: after a
/// restart nobody's request is known, and a sign-in that was under way is
/// started again.
#[derive(Clone, Default)]
pub(super) struct CodexPeople {
    /// The account whose instances are known since the server started. Its
    /// first list, and no later one, can name people the server did not see
    /// sign in. An empty one does not count: a daemon that did not find its
    /// storage may send it, and it names nobody.
    listed: Option<Uuid>,
    requests: Vec<Request>,
    /// Whose logins the last list has as it says itself.
    logins: BTreeMap<String, Login>,
    /// Whom the server last knew to be signed in to an instance, and has not
    /// heard to be signed out. It outlives lists that leave the instance out
    /// or say otherwise, as an older list does that was restored. Only a claim
    /// that is believed, or not decided yet, is in here.
    known: BTreeMap<String, Login>,
}

impl CodexPeople {
    /// `action` of `person` goes out to the daemon of `account` as `id`.
    pub(super) fn asked(
        &mut self,
        id: &str,
        account: Uuid,
        person: Uuid,
        action: &CodexInstanceAction,
    ) {
        let (instance_id, asked) = match action {
            CodexInstanceAction::SignIn { instance_id, .. } => (instance_id, Asked::SignIn),
            CodexInstanceAction::SignOut { instance_id } => (instance_id, Asked::SignOut),
            CodexInstanceAction::Delete { instance_id } => (instance_id, Asked::Delete),
            CodexInstanceAction::Add { .. }
            | CodexInstanceAction::Rename { .. }
            | CodexInstanceAction::CancelSignIn { .. } => return,
        };
        // A daemon that neither answers nor reports must not make this grow.
        self.requests
            .retain(|request| request.started || request.sent.elapsed() < REQUEST_LIMIT);
        self.requests.push(Request {
            id: id.to_string(),
            account,
            instance_id: instance_id.clone(),
            person,
            asked,
            started: false,
            sent: Instant::now(),
        });
    }

    /// The daemon answered `id`, or it was never sent.
    pub(super) fn answered(&mut self, id: &str, accepted: bool) {
        if accepted {
            for request in &mut self.requests {
                request.started |= request.id == id;
            }
        } else {
            self.requests.retain(|request| request.id != id);
        }
    }

    /// The people in `report` who are believed only if they have access to
    /// the machine now. The first list of `account` since the server started
    /// has logins of any age, and sign-ins it passed on before.
    pub(super) fn to_check(&self, account: Uuid, report: &CodexMachineReport) -> Vec<Uuid> {
        let first = self.listed != Some(account);
        let mut people = Vec::new();
        for instance in &report.instances {
            let undecided = self
                .known
                .get(&instance.instance_id)
                .is_some_and(|login| login.believed.is_none());
            people.extend(instance.signed_in_by.filter(|_| first || undecided));
            let pending = instance.pending.as_ref().filter(|_| first);
            people.extend(pending.map(|pending| pending.requested_by));
        }
        people.sort();
        people.dedup();
        people
    }

    /// Take from `report`, which the daemon of `account` sent after
    /// `previous`, every person the server does not know to be there, with the
    /// code or the message that would be theirs. `access` answers
    /// [`Self::to_check`]. Returns each sign-in that completed, once.
    ///
    /// The state `Unknown` leaves open whose login it is, so a daemon may then
    /// name nobody. The person before stays, or a directory opened to others
    /// for a moment would keep their login from ever ending with their access.
    pub(super) fn settle(
        &mut self,
        account: Uuid,
        report: &mut CodexMachineReport,
        previous: Option<&CodexMachineReport>,
        access: &HashMap<Uuid, bool>,
    ) -> Vec<(String, Uuid)> {
        let first = self.listed != Some(account);
        if first {
            self.logins.clear();
        }
        if first && !report.instances.is_empty() {
            self.listed = Some(account);
            self.known.clear();
        }
        self.requests.retain(|request| request.account == account);
        let mut completed = Vec::new();
        let mut logins = BTreeMap::new();
        for instance in &mut report.instances {
            let id = instance.instance_id.as_str();
            // Whose requests this report ends.
            let mut ended = Vec::new();

            let told = previous
                .into_iter()
                .flat_map(|previous| &previous.instances)
                .find(|before| before.instance_id == id)
                .and_then(|before| before.failure.as_ref());
            if let Some(failure) = &instance.failure {
                if told != Some(failure) {
                    let person = failure.requested_by;
                    if self.requests.iter().any(|request| {
                        request.asked != Asked::SignInBefore && request.is_by(person, id)
                    }) {
                        ended.push(person);
                    } else {
                        instance.failure = None;
                    }
                }
            }

            let mut under_way = None;
            if let Some(pending) = &mut instance.pending {
                let request = self.requests.iter_mut().find(|request| {
                    request.asked == Asked::SignIn
                        && request.is_by(pending.requested_by, id)
                        && request.sent.elapsed() < REQUEST_LIMIT
                });
                if let Some(request) = request {
                    request.started = true;
                    under_way = Some(request.person);
                } else {
                    let person = pending.requested_by;
                    if first && access.get(&person) == Some(&true) {
                        self.requests.push(Request {
                            id: String::new(),
                            account,
                            instance_id: id.to_string(),
                            person,
                            asked: Asked::SignInBefore,
                            started: true,
                            sent: Instant::now(),
                        });
                    }
                    if self.requests.iter().any(|request| {
                        request.asked == Asked::SignInBefore && request.is_by(person, id)
                    }) {
                        under_way = Some(person);
                    }
                    pending.requested_by = NOBODY;
                    pending.code = None;
                }
            }

            let before = self.logins.remove(id);
            let login = match (instance.state, instance.signed_in_by) {
                (CodexSignInState::SignedOut, _) => {
                    self.known.remove(id);
                    None
                }
                (CodexSignInState::SignedIn, None) => None,
                (CodexSignInState::Unknown, None) => before,
                (state, Some(person)) => {
                    let completes = |asked: Asked| {
                        state == CodexSignInState::SignedIn
                            && self
                                .requests
                                .iter()
                                .any(|request| request.asked == asked && request.is_by(person, id))
                    };
                    let known = self.known.get(id).filter(|login| login.person == person);
                    let believed = if completes(Asked::SignIn) {
                        completed.push((id.to_string(), person));
                        ended.push(person);
                        Some(true)
                    } else if completes(Asked::SignInBefore) {
                        ended.push(person);
                        Some(true)
                    } else {
                        match known {
                            Some(login) if login.believed.is_some() => login.believed,
                            None if !first => Some(false),
                            _ => access.get(&person).copied(),
                        }
                    };
                    let login = Login { person, believed };
                    if believed != Some(false) {
                        self.known.insert(id.to_string(), login.clone());
                    } else if known.is_some() {
                        self.known.remove(id);
                    }
                    Some(login)
                }
            };

            self.requests.retain(|request| {
                let done = match request.asked {
                    Asked::SignIn | Asked::SignInBefore => under_way != Some(request.person),
                    Asked::SignOut => instance.state == CodexSignInState::SignedOut,
                    // Until the instance is gone from the report.
                    Asked::Delete => false,
                };
                request.instance_id != id
                    || !(ended.contains(&request.person)
                        || request.started && done
                        || request.sent.elapsed() >= REQUEST_LIMIT)
            });

            instance.signed_in_by = login
                .as_ref()
                .filter(|login| login.believed == Some(true))
                .map(|login| login.person);
            if let Some(login) = login {
                logins.insert(id.to_string(), login);
            }
        }
        self.logins = logins;
        // Of an instance that is gone. One that was deleted stays gone.
        let is_there = |id: &str| {
            report
                .instances
                .iter()
                .any(|instance| instance.instance_id == id)
        };
        self.requests.retain(|request| {
            let gone = request.started && !is_there(&request.instance_id);
            if gone && request.asked == Asked::Delete {
                self.known.remove(&request.instance_id);
            }
            !gone
        });
        // A daemon that makes up ever new instances must not make this grow.
        if self.known.len() > 2 * CODEX_INSTANCES_MAX {
            self.known.retain(|id, _| is_there(id));
        }
        completed
    }

    /// Whose logins the machine had in its last list as it says itself,
    /// believed or not.
    pub(super) fn logins(&self) -> impl Iterator<Item = CodexLogin> + '_ {
        self.logins.iter().map(|(instance_id, login)| CodexLogin {
            instance_id: instance_id.clone(),
            person: login.person,
            believed: login.believed == Some(true),
        })
    }

    /// Whether the machine says that `person` has a login on `instance_id`.
    pub(super) fn has_login(&self, instance_id: &str, person: Uuid) -> bool {
        self.logins
            .get(instance_id)
            .is_some_and(|login| login.person == person)
    }

    #[cfg(test)]
    pub(super) fn let_time_pass(&mut self, time: Duration) {
        for request in &mut self.requests {
            request.sent -= time;
        }
    }
}
