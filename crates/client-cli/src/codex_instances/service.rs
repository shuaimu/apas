//! The state of this machine's Codex instances, and what the server may ask
//! for (Decision 7 of the design).
//!
//! The state is behind a plain mutex that is never held across a file
//! operation or an `await`, so a launch can ask from any thread. Requests are
//! checked one after another in the order they came. What takes time, a
//! sign-in or a sign-out, runs in a task of its own; its outcome is a new
//! report.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use shared::{
    is_codex_instance_id, CodexAccountLabel, CodexDeviceCode, CodexInstanceAction,
    CodexInstanceCommand, CodexInstanceReport, CodexMachineReport, CodexPendingSignIn,
    CodexSignInFailure, CodexSignInState, DaemonToServer, UsageLimits,
};
use tokio::sync::{broadcast, mpsc, watch, Notify};
use uuid::Uuid;

use super::app_server::{self, AppServer, CodexError, Processes};
use super::storage::{new_sign_in, ChangeError, InstanceDir, Record, Storage, Unavailable};
use super::{CodexInstancePaths, InstanceEvent, TabLease, MISSING_STATUS, SIGNED_OUT_STATUS};

/// How many events a slow project may fall behind before it misses one.
const EVENT_CAPACITY: usize = 64;
/// How many requests are remembered, to answer a repeated one as the first.
const REMEMBERED_REQUESTS: usize = 100;

pub(super) struct Timings {
    /// For Codex to start and answer. A loaded machine took 19 seconds.
    pub answer: Duration,
    /// OpenAI's codes live this long.
    pub code_lifetime: Duration,
    /// For Codex to end by itself once its input is closed.
    pub close: Duration,
    /// How long a sign-out waits for the instance's tabs to end.
    pub tabs: Duration,
    /// How often the tabs that have not ended are told again.
    pub remind: Duration,
    /// How often the login files are looked for.
    pub check: Duration,
    /// How long the server has to wait after a login could not be removed.
    pub retry: Duration,
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            answer: Duration::from_secs(60),
            code_lifetime: Duration::from_secs(15 * 60),
            close: Duration::from_secs(5),
            tabs: Duration::from_secs(15),
            remind: Duration::from_secs(2),
            check: Duration::from_secs(5),
            retry: Duration::from_secs(5 * 60),
        }
    }
}

/// What the service needs from outside. Tests replace each.
pub(super) struct Settings {
    pub hostname: String,
    pub storage: Box<dyn Fn() -> Result<Storage, Unavailable> + Send + Sync>,
    /// The Codex to run. Blocking.
    pub program: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    pub usage_url: String,
    pub timings: Timings,
}

#[derive(Clone)]
pub(crate) struct Service(Arc<Inner>);

// Not derived: the state holds names, emails and codes.
impl fmt::Debug for Service {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CodexInstances")
    }
}

struct Inner {
    settings: Settings,
    state: Mutex<State>,
    events: broadcast::Sender<InstanceEvent>,
    /// Counts up with every change, of the report or of the running tabs.
    changed: watch::Sender<u64>,
    /// Look at the login files now rather than at the next tick.
    look_now: Notify,
    processes: Arc<Processes>,
    requests: OnceLock<mpsc::UnboundedSender<Request>>,
}

struct Request {
    command: CodexInstanceCommand,
    answer_to: mpsc::UnboundedSender<DaemonToServer>,
}

struct State {
    storage: Result<Storage, Unavailable>,
    /// This process is the machine's daemon, the only writer. Any other one
    /// reads the list again each time.
    in_charge: bool,
    stopping: bool,
    entries: Vec<Entry>,
    next_lease: u64,
}

/// What the last look at an instance's directory found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Login,
    NoLogin,
    /// A directory is a link or open to others, or the login is a link. It is
    /// not used, because it may lead to the Default login.
    NotPrivate,
}

fn look(dir: &InstanceDir) -> Found {
    if !dir.is_private() {
        Found::NotPrivate
    } else if dir.login_stored() {
        Found::Login
    } else {
        Found::NoLogin
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Closing {
    SignOut,
    Delete,
}

impl Closing {
    fn status(self) -> &'static str {
        match self {
            Self::SignOut => SIGNED_OUT_STATUS,
            Self::Delete => MISSING_STATUS,
        }
    }
}

struct SignIn {
    requested_by: Uuid,
    /// In memory only.
    code: Option<CodexDeviceCode>,
    /// Set to true to end it.
    cancel: watch::Sender<bool>,
}

pub(super) struct Entry {
    record: Record,
    dir: InstanceDir,
    found: Found,
    /// The list on disk has this record's `sign_in`.
    sign_in_stored: bool,
    closing: Option<Closing>,
    sign_in: Option<SignIn>,
    failure: Option<CodexSignInFailure>,
    limits: Option<UsageLimits>,
    fetching_limits: bool,
    /// Codex was asked whose login this is, with or without an answer.
    asked_account: bool,
    /// The private Codex that is being asked this. A sign-out ends it first,
    /// by setting this to true, because it holds the login too.
    asking: Option<watch::Sender<bool>>,
    /// Counts up whenever the login may have changed. What was read about an
    /// earlier one is then thrown away.
    login: u64,
    leases: HashMap<u64, (Uuid, u32)>,
    /// A tab outlived the sign-out. Its Codex can still write the login back,
    /// so whatever appears is removed until that tab has ended.
    sweeping: bool,
    /// Deleted, and kept only while `sweeping`.
    deleted: bool,
    /// The server does not get to sign it out again before this.
    retry_after: Option<Instant>,
}

impl Entry {
    fn new(record: Record, dir: InstanceDir, found: Found) -> Self {
        let limits = (found == Found::Login).then(|| dir.read_limits()).flatten();
        Self {
            sign_in_stored: record.sign_in.is_some(),
            record,
            dir,
            found,
            closing: None,
            sign_in: None,
            failure: None,
            limits,
            fetching_limits: false,
            asked_account: false,
            asking: None,
            login: 0,
            leases: HashMap::new(),
            sweeping: false,
            deleted: false,
            retry_after: None,
        }
    }

    /// The status of a tab that may not start now.
    fn refuses_launch(&self) -> Option<&'static str> {
        if self.deleted {
            Some(MISSING_STATUS)
        } else if let Some(closing) = self.closing {
            Some(closing.status())
        } else if self.found != Found::Login {
            Some(SIGNED_OUT_STATUS)
        } else {
            None
        }
    }

    /// End the private Codex processes that hold this login.
    fn cancel_all(&self) {
        let sign_in = self.sign_in.as_ref().map(|sign_in| &sign_in.cancel);
        for cancel in sign_in.into_iter().chain(&self.asking) {
            cancel.send_replace(true);
        }
    }

    fn is_quiet(&self) -> bool {
        self.sign_in.is_none() && self.asking.is_none()
    }

    /// Tabs, not processes: a tab whose agent is being replaced can be counted
    /// in twice for a moment.
    fn running_tabs(&self) -> usize {
        self.leases.values().collect::<HashSet<_>>().len()
    }

    /// Which login this is, for a tab's lease. A login that appeared without
    /// APAS gets its text here, when the first one asks.
    fn which_sign_in(&mut self) -> &str {
        let stored = &mut self.sign_in_stored;
        self.record.sign_in.get_or_insert_with(|| {
            *stored = false;
            new_sign_in()
        })
    }

    fn login_is_gone(&mut self, found: Found) {
        self.record.forget_login();
        self.found = found;
        self.limits = None;
        self.asked_account = false;
        self.login += 1;
    }

    fn report(&self) -> CodexInstanceReport {
        let signed_in = self.found == Found::Login;
        CodexInstanceReport {
            instance_id: self.record.id.clone(),
            name: self.record.name.clone(),
            state: match self.found {
                Found::Login => CodexSignInState::SignedIn,
                Found::NoLogin => CodexSignInState::SignedOut,
                Found::NotPrivate => CodexSignInState::Unknown,
            },
            signed_in_by: self.record.signed_in_by.filter(|_| signed_in),
            signed_in_at: self.record.signed_in_at.clone().filter(|_| signed_in),
            account: self.record.account.clone().filter(|_| signed_in),
            pending: self
                .sign_in
                .as_ref()
                .filter(|sign_in| !*sign_in.cancel.borrow())
                .map(|sign_in| CodexPendingSignIn {
                    requested_by: sign_in.requested_by,
                    code: sign_in.code.clone(),
                }),
            failure: self.failure.clone(),
            limits: self.limits.clone().filter(|_| signed_in),
            running_tabs: self.running_tabs() as u32,
        }
    }
}

/// How a sign-in ended without a login.
enum SignInEnd {
    Cancelled,
    Expired,
    /// Codex says it succeeded, and there is no login file.
    NotStored,
    NotRecorded(ChangeError),
    Codex(CodexError),
}

impl From<CodexError> for SignInEnd {
    fn from(error: CodexError) -> Self {
        Self::Codex(error)
    }
}

/// Run file operations away from the runtime, which every project shares.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    // A test captures the log of its own thread.
    #[cfg(test)]
    let work = {
        let log = tracing::dispatcher::get_default(Clone::clone);
        move || tracing::dispatcher::with_default(&log, work)
    };
    tokio::task::spawn_blocking(work)
        .await
        .expect("a file operation on a Codex instance panicked")
}

async fn cancelled(cancel: &mut watch::Receiver<bool>) {
    // The sender lives in the entry for as long as the sign-in does.
    if cancel.wait_for(|cancel| *cancel).await.is_err() {
        std::future::pending::<()>().await;
    }
}

impl Service {
    /// This user's instances on this machine, read only until
    /// [`Service::take_charge`].
    #[cfg(not(test))]
    pub fn for_this_machine() -> Self {
        Self::new(Settings {
            hostname: hostname::get()
                .ok()
                .and_then(|name| name.into_string().ok())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "this machine".to_string()),
            storage: Box::new(Storage::for_this_machine),
            program: Arc::new(app_server::installed_program),
            usage_url: crate::usage::CODEX_USAGE_API_URL.to_string(),
            timings: Timings::default(),
        })
    }

    pub(super) fn new(settings: Settings) -> Self {
        let service = Self(Arc::new(Inner {
            settings,
            state: Mutex::new(State {
                storage: Err(Unavailable::NoPrivateStorage),
                in_charge: false,
                stopping: false,
                entries: Vec::new(),
                next_lease: 0,
            }),
            events: broadcast::channel(EVENT_CAPACITY).0,
            changed: watch::channel(0).0,
            look_now: Notify::new(),
            processes: Arc::default(),
            requests: OnceLock::new(),
        }));
        service.load();
        service
    }

    /// As the machine's daemon: finish what an earlier one left half-done,
    /// and from now on answer requests and look after the logins.
    pub fn take_charge(&self) {
        let (requests, received) = mpsc::unbounded_channel();
        if self.0.requests.set(requests).is_err() {
            return;
        }
        self.state().in_charge = true;
        self.load();
        if let Err(why) = &self.state().storage {
            tracing::warn!(?why, "this machine cannot keep Codex instances");
        }
        tokio::spawn(self.clone().answer_requests(received));
        tokio::spawn(self.clone().keep_looking());
    }

    /// Read the list and the directories. Entries this process already has
    /// keep their tabs.
    fn load(&self) {
        let in_charge = self.state().in_charge;
        let found = (self.0.settings.storage)().and_then(|storage| {
            if in_charge {
                storage.clean_up();
            }
            let list = storage.list()?;
            Ok((storage, list))
        });
        let (storage, loaded) = match found {
            Ok((storage, list)) => {
                let loaded = list
                    .into_iter()
                    .map(|record| {
                        let dir = storage.dir(&record.id);
                        let found = look(&dir);
                        Entry::new(record, dir, found)
                    })
                    .collect();
                (Ok(storage), loaded)
            }
            Err(unavailable) => (Err(unavailable), Vec::new()),
        };
        let mut state = self.state();
        state.storage = storage;
        let mut known: HashMap<String, Entry> = state
            .entries
            .drain(..)
            .map(|entry| (entry.record.id.clone(), entry))
            .collect();
        state.entries = loaded;
        for entry in &mut state.entries {
            if let Some(known) = known.remove(&entry.record.id) {
                entry.leases = known.leases;
            }
        }
        drop(state);
        self.changed();
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn timings(&self) -> &Timings {
        &self.0.settings.timings
    }

    fn hostname(&self) -> &str {
        &self.0.settings.hostname
    }

    fn changed(&self) {
        self.0.changed.send_modify(|count| *count += 1);
    }

    // ---- What tabs use -------------------------------------------------

    /// A process that is not the daemon hears of no change, so it looks.
    fn follow_the_daemon(&self) {
        if !self.state().in_charge {
            self.load();
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<InstanceEvent> {
        self.0.events.subscribe()
    }

    pub fn begin_launch(
        &self,
        instance_id: &str,
        project_id: Uuid,
        pane_id: u32,
    ) -> Result<(CodexInstancePaths, TabLease), String> {
        // Before anything else: the id comes from `.apas` or from the wire.
        if !is_codex_instance_id(instance_id) {
            return Err(MISSING_STATUS.to_string());
        }
        self.follow_the_daemon();
        let dir = self
            .with(instance_id, |entry| match entry.refuses_launch() {
                Some(status) => Err(status),
                None => Ok(entry.dir.clone()),
            })
            .unwrap_or(Err(MISSING_STATUS))?;
        // What is known can be some seconds old. A tab that starts without a
        // login would ask its person for one.
        let found = look(&dir);
        let mut state = self.state();
        let lease = state.next_lease;
        // Decided and counted in one step: a sign-out that begins now finds
        // this tab and waits for it.
        let entry = state
            .entries
            .iter_mut()
            .find(|entry| entry.record.id == instance_id)
            .ok_or(MISSING_STATUS)?;
        if let Some(status) = entry.refuses_launch() {
            return Err(status.to_string());
        }
        if found != Found::Login {
            return Err(SIGNED_OUT_STATUS.to_string());
        }
        entry.leases.insert(lease, (project_id, pane_id));
        let sign_in = entry.which_sign_in().to_string();
        state.next_lease += 1;
        drop(state);
        self.changed();
        Ok((
            dir.paths(),
            TabLease {
                service: self.clone(),
                instance_id: instance_id.to_string(),
                lease,
                sign_in,
            },
        ))
    }

    pub(super) fn tab_ended(&self, instance_id: &str, lease: u64) {
        let last_of_a_sign_out = self
            .with(instance_id, |entry| {
                entry.leases.remove(&lease);
                entry.sweeping && entry.leases.is_empty()
            })
            .unwrap_or(false);
        if last_of_a_sign_out {
            self.0.look_now.notify_one();
        }
        self.changed();
    }

    pub fn paths(&self, instance_id: &str) -> Option<CodexInstancePaths> {
        self.follow_the_daemon();
        self.with(instance_id, |entry| {
            (!entry.deleted).then(|| entry.dir.paths())
        })?
    }

    pub fn is_usable(&self, instance_id: &str) -> bool {
        self.follow_the_daemon();
        self.with(instance_id, |entry| entry.refuses_launch().is_none())
            .unwrap_or(false)
    }

    /// `None` when there is no such instance.
    fn with<T>(&self, id: &str, act: impl FnOnce(&mut Entry) -> T) -> Option<T> {
        self.state()
            .entries
            .iter_mut()
            .find(|entry| entry.record.id == id)
            .map(act)
    }

    // ---- What the daemon uses ------------------------------------------

    /// A count that changes whenever the report may have changed.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.0.changed.subscribe()
    }

    /// Everything, for the server. It holds names, emails and codes: send it,
    /// and do not log it.
    pub fn report(&self) -> CodexMachineReport {
        let state = self.state();
        CodexMachineReport {
            unavailable_reason: state
                .storage
                .as_ref()
                .err()
                .map(|why| self.unavailable_text(*why)),
            instances: state
                .entries
                .iter()
                .filter(|entry| !entry.deleted)
                .map(Entry::report)
                .collect(),
        }
    }

    /// Take a request. Exactly one receipt goes to `answer_to`, once the
    /// request is checked and started.
    pub fn submit(
        &self,
        command: CodexInstanceCommand,
        answer_to: mpsc::UnboundedSender<DaemonToServer>,
    ) {
        if let Some(requests) = self.0.requests.get() {
            let _ = requests.send(Request { command, answer_to });
        }
    }

    /// Fetch the limits of each instance that has a running tab, unless they
    /// are recent. Returns at once.
    pub fn refresh_limits(&self) {
        let due: Vec<String> = self
            .state()
            .entries
            .iter()
            .filter(|entry| {
                !entry.leases.is_empty()
                    && !entry.limits.as_ref().is_some_and(|limits| {
                        // The daemon also asks after each reconnect.
                        crate::usage::fetched_within(limits, chrono::Duration::minutes(10))
                    })
            })
            .map(|entry| entry.record.id.clone())
            .collect();
        for id in due {
            tokio::spawn(self.clone().fetch_limits(id));
        }
    }

    /// End sign-ins under way and every process of this module. Requests that
    /// come later are refused.
    pub async fn stop(&self) {
        // Nothing new starts, for good: this process is about to end.
        std::mem::forget(self.0.processes.hold());
        let mut state = self.state();
        state.stopping = true;
        state.entries.iter().for_each(Entry::cancel_all);
        drop(state);
        let quiet = |service: &Self| {
            service.0.processes.is_empty()
                && service
                    .state()
                    .entries
                    .iter()
                    .all(|entry| entry.is_quiet() && entry.closing.is_none())
        };
        let mut changes = self.changes();
        let limit = self.timings().close + Duration::from_secs(3);
        let _ = tokio::time::timeout(limit, async {
            while !quiet(self) {
                let _ = tokio::time::timeout(Duration::from_millis(100), changes.changed()).await;
            }
        })
        .await;
        let processes = self.0.processes.clone();
        blocking(move || processes.end_all()).await;
    }

    pub fn end_processes(&self) -> impl Drop {
        let hold = self.0.processes.hold();
        self.0.processes.end_all();
        hold
    }

    // ---- Requests ------------------------------------------------------

    async fn answer_requests(self, mut requests: mpsc::UnboundedReceiver<Request>) {
        let mut answered = VecDeque::<(String, Result<String, String>)>::new();
        while let Some(Request { command, answer_to }) = requests.recv().await {
            let first = answered
                .iter()
                .find(|(request_id, _)| *request_id == command.request_id)
                .map(|(_, answer)| answer.clone());
            let answer = match first {
                Some(answer) => answer,
                None => {
                    let answer = self.act(command.action, command.requested_by).await;
                    answered.push_back((command.request_id.clone(), answer.clone()));
                    if answered.len() > REMEMBERED_REQUESTS {
                        answered.pop_front();
                    }
                    answer
                }
            };
            let (accepted, reason, instance_id) = match answer {
                Ok(instance_id) => (true, None, Some(instance_id)),
                Err(reason) => (false, Some(reason), None),
            };
            // A connection that has ended meanwhile gets no answer; the
            // server has given up on this one too.
            let _ = answer_to.send(DaemonToServer::CodexInstanceReceipt {
                request_id: command.request_id,
                accepted,
                reason,
                instance_id,
            });
        }
    }

    /// Check and start one request. The instance it is about, or why not.
    async fn act(
        &self,
        action: CodexInstanceAction,
        requested_by: Option<Uuid>,
    ) -> Result<String, String> {
        if self.state().stopping {
            return Err(format!(
                "APAS on {} is stopping. Nothing was changed.",
                self.hostname()
            ));
        }
        let (what, id) = match action {
            CodexInstanceAction::Add { name } => ("added", self.add(name).await?),
            CodexInstanceAction::Rename { instance_id, name } => {
                ("renamed", self.rename(instance_id, name).await?)
            }
            CodexInstanceAction::Delete { instance_id } => (
                "deleting",
                self.begin_closing(instance_id, Closing::Delete, requested_by)
                    .await?,
            ),
            // The server checks the notice; it knows the current one.
            CodexInstanceAction::SignIn { instance_id, .. } => (
                "signing in to",
                self.begin_sign_in(instance_id, requested_by).await?,
            ),
            CodexInstanceAction::CancelSignIn { instance_id } => (
                "cancelling the sign-in to",
                self.cancel_sign_in(instance_id)?,
            ),
            CodexInstanceAction::SignOut { instance_id } => (
                "signing out",
                self.begin_closing(instance_id, Closing::SignOut, requested_by)
                    .await?,
            ),
        };
        tracing::info!(
            instance_id = %id,
            by_server = requested_by.is_none(),
            "{what} a Codex instance"
        );
        Ok(id)
    }

    async fn add(&self, name: String) -> Result<String, String> {
        let storage = self.storage()?;
        let hostname = self.hostname().to_string();
        let added = blocking(move || {
            let record = storage.add(&name, &hostname)?;
            let dir = storage.dir(&record.id);
            let found = look(&dir);
            Ok((record, dir, found))
        });
        let (record, dir, found) = added.await.map_err(|error| self.change_text(error))?;
        let id = record.id.clone();
        self.state().entries.push(Entry::new(record, dir, found));
        self.changed();
        Ok(id)
    }

    async fn rename(&self, id: String, name: String) -> Result<String, String> {
        let storage = self.storage()?;
        self.known(&id)?;
        let hostname = self.hostname().to_string();
        let renamed = {
            let id = id.clone();
            blocking(move || storage.rename(&id, &name, &hostname))
        };
        let name = renamed.await.map_err(|error| self.change_text(error))?;
        self.with(&id, |entry| entry.record.name = name);
        self.changed();
        Ok(id)
    }

    async fn begin_sign_in(
        &self,
        id: String,
        requested_by: Option<Uuid>,
    ) -> Result<String, String> {
        self.storage()?;
        let Some(person) = requested_by else {
            return Err("A sign-in needs the person who asks for it.".into());
        };
        let found = self.look_again(&id).await?;
        let (cancel, cancelled) = watch::channel(false);
        let dir = self
            .with(&id, |entry| {
                if entry.closing.is_some() {
                    return Err("This Codex login is being signed out. Try again in a moment.");
                }
                if let Some(under_way) = &entry.sign_in {
                    return Err(if *under_way.cancel.borrow() {
                        "The last sign-in is still ending. Try again in a moment."
                    } else {
                        "A sign-in to this Codex login is already under way."
                    });
                }
                if found == Found::Login {
                    return Err("This Codex login is already signed in. Sign it out first.");
                }
                if found == Found::NotPrivate {
                    return Err("This Codex login's directory is open to others or leads elsewhere, so it is not used. Delete the login and add another.");
                }
                if entry.sweeping || entry.asking.is_some() {
                    // Its Codex still has the earlier login and could write it
                    // over the new one.
                    return Err(
                        "Something that used the earlier login is still ending. Try again in a moment.",
                    );
                }
                entry.failure = None;
                entry.sign_in = Some(SignIn {
                    requested_by: person,
                    code: None,
                    cancel,
                });
                Ok(entry.dir.clone())
            })
            .unwrap_or_else(|| Err("This Codex login no longer exists."))?;
        self.changed();
        tokio::spawn(self.clone().sign_in(id.clone(), dir, person, cancelled));
        Ok(id)
    }

    fn cancel_sign_in(&self, id: String) -> Result<String, String> {
        self.known(&id)?;
        let cancelled = self
            .with(&id, |entry| match &entry.sign_in {
                Some(sign_in) => !sign_in.cancel.send_replace(true),
                None => false,
            })
            .unwrap_or(false);
        if !cancelled {
            return Err("No sign-in to this Codex login is under way.".into());
        }
        self.changed();
        Ok(id)
    }

    async fn begin_closing(
        &self,
        id: String,
        closing: Closing,
        requested_by: Option<Uuid>,
    ) -> Result<String, String> {
        let storage = self.storage()?;
        let found = self.look_again(&id).await?;
        let dir = self
            .with(&id, |entry| {
                if entry.closing.is_some() {
                    return Err("This Codex login is already being signed out.");
                }
                if closing == Closing::SignOut && found == Found::NoLogin {
                    return Err("This Codex login is already signed out.");
                }
                // The server asks again with every report. A login that
                // cannot be removed must not become a tight loop.
                if requested_by.is_none()
                    && entry
                        .retry_after
                        .is_some_and(|after| Instant::now() < after)
                {
                    return Err("This login could not be removed a moment ago.");
                }
                entry.closing = Some(closing);
                entry.failure = None;
                entry.cancel_all();
                Ok(entry.dir.clone())
            })
            .unwrap_or_else(|| Err("This Codex login no longer exists."))?;
        self.changed();
        tokio::spawn(
            self.clone()
                .close(storage, id.clone(), dir, closing, requested_by),
        );
        Ok(id)
    }

    fn storage(&self) -> Result<Storage, String> {
        let storage = self.state().storage.clone();
        storage.map_err(|why| self.unavailable_text(why))
    }

    fn known(&self, id: &str) -> Result<InstanceDir, String> {
        // An id from the wire: nothing builds a path from it before this.
        is_codex_instance_id(id)
            .then(|| self.with(id, |entry| (!entry.deleted).then(|| entry.dir.clone())))
            .flatten()
            .flatten()
            .ok_or_else(|| format!("This Codex login no longer exists on {}.", self.hostname()))
    }

    /// What is there now, for a decision that five seconds could make wrong.
    async fn look_again(&self, id: &str) -> Result<Found, String> {
        let dir = self.known(id)?;
        Ok(blocking(move || look(&dir)).await)
    }

    // ---- Sign-in -------------------------------------------------------

    async fn sign_in(
        self,
        id: String,
        dir: InstanceDir,
        person: Uuid,
        mut cancel: watch::Receiver<bool>,
    ) {
        let end = match self.try_sign_in(&id, &dir, person, &mut cancel).await {
            Ok(()) => {
                tracing::info!(instance_id = %id, "signed in to a Codex instance");
                return self.fetch_limits(id).await;
            }
            Err(end) => end,
        };
        let failure = self.sign_in_text(&end);
        tracing::info!(instance_id = %id, end = end.kind(), "a Codex sign-in ended without a login");
        // The last step of a sign-in can meet its cancellation, or its end.
        // A login nobody expects any more is not kept.
        let left_behind = {
            let dir = dir.clone();
            blocking(move || look(&dir) == Found::Login).await
        };
        if left_behind {
            if let Err(kind) = self.take_login_away(&id, &dir).await {
                tracing::warn!(instance_id = %id, %kind, "an unwanted Codex login could not be removed");
            }
        }
        self.forget_login_on_disk(&id).await;
        let found = blocking(move || look(&dir)).await;
        self.with(&id, |entry| {
            entry.sign_in = None;
            entry.login_is_gone(found);
            entry.failure = failure.map(|message| CodexSignInFailure {
                requested_by: person,
                message,
            });
        });
        self.changed();
    }

    async fn try_sign_in(
        &self,
        id: &str,
        dir: &InstanceDir,
        person: Uuid,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), SignInEnd> {
        let start = async {
            let mut server = self.start_codex(dir).await?;
            let sign_in = server.start_sign_in().await?;
            Ok::<_, CodexError>((server, sign_in))
        };
        // Leaving either of these waits drops Codex, which ends all of it.
        let (mut server, sign_in) = tokio::select! {
            started = tokio::time::timeout(self.timings().answer, start) => {
                started.map_err(|_| CodexError::NoAnswer)??
            }
            () = cancelled(cancel) => return Err(SignInEnd::Cancelled),
        };

        let lifetime = self.timings().code_lifetime;
        let expires = Instant::now() + lifetime;
        let expires_at = chrono::Utc::now()
            + chrono::Duration::from_std(lifetime).unwrap_or(chrono::Duration::zero());
        let code = CodexDeviceCode {
            verification_url: sign_in.verification_url,
            user_code: sign_in.user_code.clone(),
            expires_at: expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        };
        self.with(id, |entry| {
            if let Some(sign_in) = &mut entry.sign_in {
                sign_in.code = Some(code);
            }
        });
        self.changed();

        let finished = tokio::select! {
            finished = server.sign_in_finished(&sign_in.login_id) => {
                finished.map_err(|error| match error {
                    // Codex counts the same minutes, from a little earlier,
                    // and words the end of them for itself.
                    CodexError::Refused(_) if expires < Instant::now() + lifetime / 30 => {
                        SignInEnd::Expired
                    }
                    CodexError::Refused(text) => SignInEnd::Codex(CodexError::Refused(
                        text.replace(&sign_in.user_code, "[code]"),
                    )),
                    error => SignInEnd::Codex(error),
                })
            }
            () = tokio::time::sleep(lifetime) => Err(SignInEnd::Expired),
            () = cancelled(cancel) => Err(SignInEnd::Cancelled),
        };
        let recorded = match finished {
            Ok(()) => self.record_sign_in(id, dir, person, cancel).await,
            Err(end) => Err(end),
        };
        match recorded {
            Ok(login) => {
                // The person is recorded already, so a daemon that ends here
                // still knows whose login it is.
                let account = tokio::select! {
                    asked = tokio::time::timeout(self.timings().answer, server.account()) => {
                        asked.ok().and_then(Result::ok).flatten()
                    }
                    () = cancelled(cancel) => None,
                };
                self.record_account(id, login, account).await;
                server.close(self.timings().close).await;
                self.with(id, |entry| entry.asking = None);
                self.changed();
                Ok(())
            }
            Err(end) => {
                if !matches!(end, SignInEnd::Codex(CodexError::Ended)) {
                    // So that OpenAI does not take the code any more.
                    let _ = tokio::time::timeout(
                        self.timings().close,
                        server.cancel_sign_in(&sign_in.login_id),
                    )
                    .await;
                }
                server.close(self.timings().close).await;
                Err(end)
            }
        }
    }

    /// Note who signed in, first on disk. The number of this login.
    async fn record_sign_in(
        &self,
        id: &str,
        dir: &InstanceDir,
        person: Uuid,
        cancel: &watch::Receiver<bool>,
    ) -> Result<u64, SignInEnd> {
        let stored = {
            let dir = dir.clone();
            blocking(move || {
                // The limits of an earlier login.
                dir.remove_limits();
                look(&dir) == Found::Login
            })
            .await
        };
        if !stored {
            return Err(SignInEnd::NotStored);
        }
        let signed_in_at = super::now();
        let note = {
            let signed_in_at = signed_in_at.clone();
            let sign_in = new_sign_in();
            move |record: &mut Record| {
                record.signed_in_by = Some(person);
                record.signed_in_at = Some(signed_in_at);
                record.account = None;
                record.sign_in = Some(sign_in);
            }
        };
        self.change_on_disk(id, note.clone())
            .await
            .map_err(SignInEnd::NotRecorded)?;
        let login = self.with(id, |entry| {
            // Under the lock that a cancellation takes: either it came
            // before, or it finds no sign-in to cancel.
            if *cancel.borrow() {
                return None;
            }
            note(&mut entry.record);
            entry.sign_in_stored = true;
            entry.asking = entry.sign_in.take().map(|sign_in| sign_in.cancel);
            entry.found = Found::Login;
            entry.limits = None;
            entry.asked_account = true;
            entry.login += 1;
            Some(entry.login)
        });
        self.changed();
        login.flatten().ok_or(SignInEnd::Cancelled)
    }

    async fn record_account(&self, id: &str, login: u64, account: Option<CodexAccountLabel>) {
        let Some(account) = account else { return };
        let same = self
            .with(id, |entry| {
                let same = entry.login == login && entry.found == Found::Login;
                if same {
                    entry.record.account = Some(account.clone());
                }
                same
            })
            .unwrap_or(false);
        if !same {
            return;
        }
        self.changed();
        if let Err(error) = self
            .change_on_disk(id, move |record| record.account = Some(account))
            .await
        {
            self.log_not_saved(id, &error);
        }
    }

    // ---- Sign-out and delete -------------------------------------------

    async fn close(
        self,
        storage: Storage,
        id: String,
        dir: InstanceDir,
        closing: Closing,
        requested_by: Option<Uuid>,
    ) {
        // No new tab starts any more. Only when the running ones have ended
        // can no Codex write the login back.
        self.end_tabs(&id, closing.status()).await;
        self.wait_until_quiet(&id).await;
        let mut removed = self.take_login_away(&id, &dir).await;
        if closing == Closing::Delete && removed == Err(ErrorKind::PermissionDenied) {
            let dir = dir.clone();
            if blocking(move || !dir.is_private()).await {
                // Its login, if it is in there and not behind a link, goes
                // with the directory.
                removed = Ok(());
            }
        }
        if removed.is_ok() {
            self.forget_login_on_disk(&id).await;
            {
                let dir = dir.clone();
                blocking(move || dir.remove_limits()).await;
            }
            self.with(&id, |entry| entry.login_is_gone(Found::NoLogin));
            if closing == Closing::Delete {
                let id = id.clone();
                removed =
                    blocking(move || storage.delete(&id))
                        .await
                        .map_err(|error| match error {
                            ChangeError::Io(kind) => kind,
                            ChangeError::Refused(_) => ErrorKind::Other,
                        });
            }
        }
        let found = blocking(move || look(&dir)).await;
        let failure = removed.err().map(|kind| {
            tracing::warn!(instance_id = %id, %kind, "a Codex instance could not be signed out or deleted");
            match closing {
                Closing::SignOut if found == Found::NotPrivate => format!(
                    "This Codex login's directory on {} is open to others or leads elsewhere, so nothing in it was touched. Delete the login instead.",
                    self.hostname()
                ),
                Closing::SignOut => format!(
                    "The stored login could not be removed from {} ({kind}). It is still signed in there.",
                    self.hostname()
                ),
                Closing::Delete => format!(
                    "This Codex login could not be deleted from {} ({kind}).",
                    self.hostname()
                ),
            }
        });
        let retry_after = Instant::now() + self.timings().retry;
        self.with(&id, |entry| {
            entry.closing = None;
            entry.sweeping = !entry.leases.is_empty();
            match failure {
                Some(message) => {
                    entry.found = found;
                    entry.login += 1;
                    entry.sweeping = false;
                    entry.retry_after = Some(retry_after);
                    entry.failure = requested_by.map(|requested_by| CodexSignInFailure {
                        requested_by,
                        message,
                    });
                }
                None => {
                    entry.retry_after = None;
                    entry.deleted = closing == Closing::Delete;
                }
            }
        });
        self.state()
            .entries
            .retain(|entry| !entry.deleted || entry.sweeping);
        self.changed();
    }

    /// Tell every project to end its tabs on this instance, and wait for them.
    async fn end_tabs(&self, id: &str, status: &'static str) {
        let mut changes = self.changes();
        let deadline = Instant::now() + self.timings().tabs;
        loop {
            // Repeated, because a tab can be between its launch and its
            // project's list of terminals when the first one arrives.
            self.tell_tabs(id, status);
            let reminder = deadline.min(Instant::now() + self.timings().remind);
            loop {
                changes.mark_unchanged();
                if self.with(id, |entry| entry.leases.is_empty()) != Some(false) {
                    return;
                }
                let left = reminder.saturating_duration_since(Instant::now());
                if tokio::time::timeout(left, changes.changed()).await.is_err() {
                    break;
                }
            }
            if Instant::now() >= deadline {
                tracing::warn!(instance_id = %id, "tabs on a Codex instance did not end in time");
                return;
            }
        }
    }

    fn tell_tabs(&self, id: &str, status: &'static str) {
        // An error means that no project runs.
        let _ = self.0.events.send(InstanceEvent::Ended {
            instance_id: id.to_string(),
            status,
        });
    }

    /// Wait for the cancelled private Codex processes to end. They have limits
    /// of their own.
    async fn wait_until_quiet(&self, id: &str) {
        let mut changes = self.changes();
        loop {
            changes.mark_unchanged();
            if self.with(id, |entry| entry.is_quiet()) != Some(false) {
                return;
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// Log out through Codex, so that OpenAI hears of it, and then make sure
    /// that the login file is gone. Only the second decides the outcome.
    async fn take_login_away(&self, id: &str, dir: &InstanceDir) -> Result<(), ErrorKind> {
        let (found, background_server) = {
            let dir = dir.clone();
            blocking(move || {
                let found = look(&dir);
                let background_server = found != Found::NotPrivate
                    && app_server::has_background_server(&dir.paths().home);
                (found, background_server)
            })
            .await
        };
        if found == Found::NotPrivate {
            // Never follow a link to someone else's login.
            return Err(ErrorKind::PermissionDenied);
        }
        if background_server {
            let stopped = match self.program().await {
                Some(program) => {
                    app_server::stop_background_server(
                        &self.0.processes,
                        &program,
                        &dir.paths(),
                        self.timings().answer,
                    )
                    .await
                }
                None => Err(CodexError::NoProgram),
            };
            if let Err(error) = stopped {
                tracing::warn!(instance_id = %id, kind = error.kind(), "Codex's background server may still run");
            }
        }
        if found == Found::Login {
            let log_out = async {
                let mut server = self.start_codex(dir).await?;
                server.log_out().await?;
                Ok::<_, CodexError>(server)
            };
            match tokio::time::timeout(self.timings().answer, log_out)
                .await
                .unwrap_or(Err(CodexError::NoAnswer))
            {
                Ok(server) => server.close(self.timings().close).await,
                Err(error) => {
                    tracing::warn!(instance_id = %id, kind = error.kind(), "Codex did not log out; its login file is removed");
                }
            }
        }
        let dir = dir.clone();
        blocking(move || {
            dir.remove_login().map_err(|error| error.kind())?;
            if dir.login_stored() {
                return Err(ErrorKind::Other);
            }
            Ok(())
        })
        .await
    }

    // ---- Looking after the logins --------------------------------------

    async fn keep_looking(self) {
        let mut ticks = tokio::time::interval(self.timings().check);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticks.tick() => {}
                () = self.0.look_now.notified() => {}
            }
            self.check().await;
        }
    }

    /// Compare what is known with what is there.
    pub(super) async fn check(&self) {
        if self.state().storage.is_err() {
            // The machine may have been set up meanwhile, as the reason asks.
            let service = self.clone();
            blocking(move || service.load()).await;
            if self.state().storage.is_ok() {
                tracing::info!("this machine can keep Codex instances now");
            }
        }
        struct Target {
            id: String,
            dir: InstanceDir,
            login: u64,
            sweep: bool,
            tabs_ended: bool,
            deleted: bool,
        }
        let targets: Vec<Target> = self
            .state()
            .entries
            .iter()
            // These two change the login themselves.
            .filter(|entry| entry.sign_in.is_none() && entry.closing.is_none())
            .map(|entry| Target {
                id: entry.record.id.clone(),
                dir: entry.dir.clone(),
                login: entry.login,
                sweep: entry.sweeping,
                tabs_ended: entry.leases.is_empty(),
                deleted: entry.deleted,
            })
            .collect();
        let looked = blocking(move || {
            targets
                .into_iter()
                .map(|target| {
                    if target.deleted {
                        target.dir.remove_all();
                    } else if target.sweep && target.dir.is_private() {
                        let _ = target.dir.remove_login();
                    }
                    let found = look(&target.dir);
                    (target, found)
                })
                .collect::<Vec<_>>()
        })
        .await;
        for (target, found) in looked {
            if target.sweep {
                if target.tabs_ended {
                    // They had ended before that last removal, so nothing
                    // comes back now.
                    self.with(&target.id, |entry| {
                        entry.sweeping = false;
                        entry.found = found;
                    });
                    self.state()
                        .entries
                        .retain(|entry| !entry.deleted || entry.sweeping);
                    self.changed();
                } else {
                    let status = if target.deleted {
                        MISSING_STATUS
                    } else {
                        SIGNED_OUT_STATUS
                    };
                    self.tell_tabs(&target.id, status);
                }
                continue;
            }
            self.apply(&target.id, target.login, found).await;
            self.store_sign_in(&target.id).await;
        }
    }

    /// Write down which login this is, if it appeared without APAS. Until that
    /// succeeds, a later daemon makes up another text, and a process from
    /// before is not taken over.
    async fn store_sign_in(&self, id: &str) {
        let unstored = self.with(id, |entry| {
            let wanted = entry.found == Found::Login
                && entry.sign_in.is_none()
                && entry.closing.is_none()
                && !entry.sweeping;
            let sign_in = wanted.then(|| entry.which_sign_in().to_string());
            sign_in.filter(|_| !entry.sign_in_stored)
        });
        let Some(sign_in) = unstored.flatten() else {
            return;
        };
        let stored = {
            let sign_in = sign_in.clone();
            self.change_on_disk(id, move |record| record.sign_in = Some(sign_in))
                .await
        };
        match stored {
            Ok(()) => {
                self.with(id, |entry| {
                    entry.sign_in_stored = entry.record.sign_in.as_ref() == Some(&sign_in);
                });
            }
            Err(error) => self.log_not_saved(id, &error),
        }
    }

    async fn apply(&self, id: &str, login: u64, found: Found) {
        enum Next {
            Nothing,
            Forget,
            AskAccount,
        }
        let (asking, cancel) = watch::channel(false);
        let mut changed = false;
        let next = self
            .with(id, |entry| {
                // Something changed the login while its file was looked for.
                if entry.login != login || entry.sign_in.is_some() || entry.closing.is_some() {
                    return Next::Nothing;
                }
                let before = std::mem::replace(&mut entry.found, found);
                changed = before != found;
                match found {
                    Found::NoLogin => {
                        let mut blank = entry.record.clone();
                        blank.forget_login();
                        if before != Found::Login && blank == entry.record {
                            return Next::Nothing;
                        }
                        tracing::info!(instance_id = %id, "a Codex instance's login is gone");
                        entry.login_is_gone(found);
                        changed = true;
                        Next::Forget
                    }
                    Found::NotPrivate => {
                        if before != found {
                            tracing::warn!(instance_id = %id, "a Codex instance's directory is not private and is not used");
                        }
                        Next::Nothing
                    }
                    Found::Login if entry.record.account.is_none() && !entry.asked_account => {
                        // Someone signed in inside a tab. Nobody knows who.
                        entry.asked_account = true;
                        entry.asking = Some(asking);
                        Next::AskAccount
                    }
                    Found::Login => Next::Nothing,
                }
            })
            .unwrap_or(Next::Nothing);
        if changed {
            self.changed();
        }
        match next {
            Next::Nothing => {}
            Next::Forget => {
                self.forget_login_on_disk(id).await;
                let dir = self.with(id, |entry| entry.dir.clone());
                if let Some(dir) = dir {
                    blocking(move || dir.remove_limits()).await;
                }
            }
            Next::AskAccount => {
                tokio::spawn(self.clone().ask_account(id.to_string(), login, cancel));
            }
        }
    }

    async fn ask_account(self, id: String, login: u64, mut cancel: watch::Receiver<bool>) {
        if let Some(dir) = self.with(&id, |entry| entry.dir.clone()) {
            let ask = async {
                let mut server = self.start_codex(&dir).await?;
                let account = server.account().await?;
                Ok::<_, CodexError>((server, account))
            };
            let asked = tokio::select! {
                asked = tokio::time::timeout(self.timings().answer, ask) => {
                    asked.unwrap_or(Err(CodexError::NoAnswer))
                }
                () = cancelled(&mut cancel) => Err(CodexError::Ended),
            };
            match asked {
                Ok((server, account)) => {
                    self.record_account(&id, login, account).await;
                    server.close(self.timings().close).await;
                }
                Err(error) => {
                    tracing::info!(instance_id = %id, kind = error.kind(), "Codex did not say whose login this is");
                }
            }
        }
        self.with(&id, |entry| entry.asking = None);
        self.changed();
    }

    async fn fetch_limits(self, id: String) {
        let target = self.with(&id, |entry| {
            let wanted = entry.refuses_launch().is_none() && !entry.fetching_limits;
            wanted.then(|| {
                entry.fetching_limits = true;
                (entry.dir.clone(), entry.login)
            })
        });
        let Some((dir, login)) = target.flatten() else {
            return;
        };
        let fetched =
            crate::usage::fetch_codex_instance_limits(&self.0.settings.usage_url, &dir.auth_file())
                .await;
        let limits = match fetched {
            Ok(limits) => Some(limits),
            Err(why) => {
                tracing::debug!(instance_id = %id, why, "a Codex instance's limits were not refreshed");
                None
            }
        };
        let keep = self
            .with(&id, |entry| {
                entry.fetching_limits = false;
                // Not the limits of a login that is gone.
                let keep = entry.login == login && limits.is_some();
                if keep {
                    entry.limits.clone_from(&limits);
                }
                keep
            })
            .unwrap_or(false);
        let (true, Some(limits)) = (keep, limits) else {
            return;
        };
        self.changed();
        blocking(move || dir.write_limits(&limits)).await.ok();
    }

    // ---- Helpers -------------------------------------------------------

    async fn program(&self) -> Option<PathBuf> {
        let program = self.0.settings.program.clone();
        blocking(move || program()).await
    }

    async fn start_codex(&self, dir: &InstanceDir) -> Result<AppServer, CodexError> {
        let program = self.program().await.ok_or(CodexError::NoProgram)?;
        AppServer::start(&self.0.processes, &program, &dir.paths()).await
    }

    async fn change_on_disk(
        &self,
        id: &str,
        change: impl FnOnce(&mut Record) + Send + 'static,
    ) -> Result<(), ChangeError> {
        // Test instances have no list.
        let Ok(storage) = self.state().storage.clone() else {
            return Ok(());
        };
        let id = id.to_string();
        blocking(move || storage.change_record(&id, change)).await
    }

    async fn forget_login_on_disk(&self, id: &str) {
        if let Err(error) = self.change_on_disk(id, Record::forget_login).await {
            // The next daemon start finds no login file and forgets it then.
            self.log_not_saved(id, &error);
        }
    }

    fn log_not_saved(&self, id: &str, error: &ChangeError) {
        if let ChangeError::Io(kind) = error {
            tracing::warn!(instance_id = %id, %kind, "the list of Codex instances could not be saved");
        }
    }

    // ---- Texts ---------------------------------------------------------

    fn unavailable_text(&self, why: Unavailable) -> String {
        let hostname = self.hostname();
        match why {
            Unavailable::NoPrivateStorage => format!(
                "{hostname} has no private local storage for Codex instances. Create /var/lib/apas/users/{} on it as the APAS runbook describes.",
                unsafe { libc::getuid() }
            ),
            Unavailable::NotPrivate => format!(
                "The directory for Codex instances on {hostname} is not private to its owner. Nothing in it is used."
            ),
            Unavailable::Unreadable => format!(
                "The list of Codex instances on {hostname} cannot be read. Nothing was changed in it."
            ),
        }
    }

    fn change_text(&self, error: ChangeError) -> String {
        match error {
            ChangeError::Refused(reason) => reason,
            ChangeError::Io(kind) => format!(
                "{} could not save the change ({kind}). Nothing was changed.",
                self.hostname()
            ),
        }
    }

    /// For the person who asked. `None` for a cancelled one, which needs no
    /// explanation.
    fn sign_in_text(&self, end: &SignInEnd) -> Option<String> {
        let hostname = self.hostname();
        Some(match end {
            SignInEnd::Cancelled => return None,
            SignInEnd::Expired => "The code expired. Get a new code.".into(),
            SignInEnd::NotStored => format!(
                "Codex did not store the login in this instance's own file on {hostname}. Check cli_auth_credentials_store in its config.toml."
            ),
            SignInEnd::NotRecorded(ChangeError::Io(kind)) => format!(
                "{hostname} could not save the sign-in ({kind}). It was signed out again."
            ),
            SignInEnd::NotRecorded(ChangeError::Refused(reason)) => reason.clone(),
            SignInEnd::Codex(error) => match error {
                CodexError::NoProgram => {
                    format!("Codex could not be started on {hostname}. Install it there, then try again.")
                }
                CodexError::TooOld => format!(
                    "Codex on {hostname} is too old to sign in from APAS. Update Codex there."
                ),
                CodexError::NoAnswer => {
                    format!("Codex on {hostname} did not answer in time. Try again.")
                }
                CodexError::Ended => {
                    format!("Codex on {hostname} ended before the sign-in was finished. Try again.")
                }
                CodexError::ForeignLink => format!(
                    "Codex on {hostname} gave a link that is not OpenAI's sign-in page. The sign-in was stopped."
                ),
                CodexError::Refused(text) if text.is_empty() => {
                    "Codex could not sign in and gave no reason. Try again.".into()
                }
                CodexError::Refused(text) => format!("Codex could not sign in: {text}"),
            },
        })
    }
}

impl SignInEnd {
    /// For a log line.
    fn kind(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
            Self::NotStored => "not_stored",
            Self::NotRecorded(_) => "not_recorded",
            Self::Codex(error) => error.kind(),
        }
    }
}

#[cfg(test)]
impl Service {
    /// Put an instance here that is in no list, for `testing`.
    pub(super) fn insert_for_test(&self, record: Record, dir: InstanceDir) {
        let found = look(&dir);
        self.state().entries.push(Entry::new(record, dir, found));
        self.changed();
    }

    pub(super) fn remove_for_test(&self, id: &str) {
        self.state().entries.retain(|entry| entry.record.id != id);
    }

    /// The steps of a sign-out or a deletion that tabs can see: launches are
    /// refused, the tabs are told, and the login is gone.
    pub(super) fn close_for_test(&self, id: &str, deleted: bool) {
        let status = if deleted {
            MISSING_STATUS
        } else {
            SIGNED_OUT_STATUS
        };
        self.with(id, |entry| {
            entry.deleted = deleted;
            let _ = entry.dir.remove_login();
            entry.login_is_gone(Found::NoLogin);
        });
        self.tell_tabs(id, status);
        self.changed();
    }

    pub(super) fn sign_in_for_test(&self, id: &str) {
        self.with(id, |entry| {
            entry.found = look(&entry.dir);
            entry.record.sign_in = Some(new_sign_in());
        });
        self.changed();
    }

    pub(super) fn running_tabs(&self, id: &str) -> usize {
        self.with(id, |entry| entry.running_tabs()).unwrap_or(0)
    }

    pub(super) fn in_charge_for_test(&self) {
        self.state().in_charge = true;
    }

    pub(super) fn has_processes(&self) -> bool {
        !self.0.processes.is_empty()
    }
}
