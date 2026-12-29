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
use tokio::task::AbortHandle;
use uuid::Uuid;

use super::app_server::{self, AppServer, CodexError, Processes};
use super::storage::{
    new_sign_in, Accepted, Access, ChangeError, Closing, InstanceDir, LoginFile, Record, Storage,
    Unavailable,
};
use super::{
    CodexInstancePaths, InstanceEvent, TabLease, MISSING_STATUS, SIGNED_OUT_STATUS,
    UNAVAILABLE_STATUS,
};

/// How many events a slow project may fall behind before it misses one.
const EVENT_CAPACITY: usize = 64;
/// How many requests are remembered, to answer a repeated one as the first.
const REMEMBERED_REQUESTS: usize = 100;
/// How often Codex is asked whose login it has while the file keeps changing.
const ACCOUNT_ATTEMPTS: usize = 3;
/// In how many checks in a row a login has to be missing before Codex is asked
/// whether it was logged out.
const MISSING_CHECKS: u32 = 3;

/// What the person who signed in hears when their login is gone again.
const BROUGHT_BACK: &str = "A Codex that still ran with the login signed out here before stored that one over yours. It was removed. Sign in again.";

pub(super) struct Timings {
    /// For Codex to start and answer. A loaded machine took 19 seconds.
    pub answer: Duration,
    /// OpenAI's codes live this long.
    pub code_lifetime: Duration,
    /// For Codex to end by itself once its input is closed.
    pub close: Duration,
    /// How long a sign-out waits for the instance's tabs to end.
    pub tabs: Duration,
    /// How long it then waits for this module's own Codex to end.
    pub quiet: Duration,
    /// How long a Codex that was ended from outside can still write its login.
    pub settle: Duration,
    /// How often the tabs that have not ended are told again.
    pub remind: Duration,
    /// How often the login files are looked for.
    pub check: Duration,
    /// How long the server has to wait after a login could not be removed.
    pub retry: Duration,
    /// The wait after Codex did not say whose login it has. It doubles each
    /// time, up to the second one.
    pub ask_again: Duration,
    pub ask_rarely: Duration,
}

impl Timings {
    pub fn next_wait(&self, last: Duration) -> Duration {
        (last * 2).clamp(self.ask_again, self.ask_rarely)
    }
}

impl Default for Timings {
    fn default() -> Self {
        Self {
            answer: Duration::from_secs(60),
            code_lifetime: Duration::from_secs(15 * 60),
            close: Duration::from_secs(5),
            tabs: Duration::from_secs(15),
            quiet: Duration::from_secs(30),
            settle: Duration::from_secs(10),
            remind: Duration::from_secs(2),
            check: Duration::from_secs(5),
            retry: Duration::from_secs(5 * 60),
            ask_again: Duration::from_secs(5),
            // For this long another person's login can have the wrong name on
            // it after Codex works again.
            ask_rarely: Duration::from_secs(60),
        }
    }
}

/// What the service needs from outside. Tests replace each.
pub(super) struct Settings {
    pub hostname: String,
    pub storage: Box<dyn Fn() -> Result<Storage, Unavailable> + Send + Sync>,
    /// The Codex to run. Blocking.
    pub program: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    /// Ends the pane hosts on an instance that no project has, and says how
    /// many there were. Blocking.
    pub end_hosts: Arc<dyn Fn(&str) -> usize + Send + Sync>,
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
    /// Held while an entry is written down, so that an older state never
    /// replaces a newer one.
    saving: tokio::sync::Mutex<()>,
    /// Held while a login that came back is removed, and while a sign-in
    /// begins: the first must not meet the login of the second.
    removing: tokio::sync::Mutex<()>,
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
    /// The tabs of instances that were known before the list could not be
    /// read any more.
    waiting_leases: HashMap<String, Leases>,
}

type Leases = HashMap<u64, (Uuid, u32)>;

/// What the last look at an instance's directory found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Login,
    NoLogin,
    /// A directory is open to others. It is not used until a sign-out has
    /// closed it.
    Open,
    /// A directory or the login is a link, or a directory is missing. It is
    /// not used, because it may lead to the Default login.
    Elsewhere,
}

fn look(dir: &InstanceDir) -> Found {
    match dir.access() {
        Access::Open => Found::Open,
        Access::Elsewhere | Access::Missing => Found::Elsewhere,
        Access::Private if dir.login_is_a_link() => Found::Elsewhere,
        Access::Private if dir.login_stored() => Found::Login,
        Access::Private => Found::NoLogin,
    }
}

/// The same, and which file a login is in.
fn look_closely(dir: &InstanceDir) -> (Found, Option<LoginFile>) {
    let found = look(dir);
    let file = (found == Found::Login).then(|| dir.login_file());
    (found, file.flatten())
}

/// The new login after a sign-out, as Codex read it from its file.
#[derive(Clone)]
struct Confirmed {
    account: Option<CodexAccountLabel>,
    file: LoginFile,
}

/// Whether Codex said the same twice about whose login it has. Without an
/// account it is another kind of login, such as an API key.
fn same_account(one: &Option<CodexAccountLabel>, other: &Option<CodexAccountLabel>) -> bool {
    match (one, other) {
        (Some(one), Some(other)) => match (&one.email, &other.email) {
            (Some(one), Some(other)) => one.eq_ignore_ascii_case(other),
            (one, other) => one == other,
        },
        (one, other) => one.is_none() && other.is_none(),
    }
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
    /// The list on disk does not have this record yet, and whether that was
    /// said in the log.
    unsaved: bool,
    save_failed: bool,
    /// A sign-out or a deletion is at work. `record.closing` is there longer:
    /// from its acceptance until nothing can bring the login back.
    closing: Option<Closing>,
    sign_in: Option<SignIn>,
    failure: Option<CodexSignInFailure>,
    limits: Option<UsageLimits>,
    fetching_limits: bool,
    /// The private Codex that is being asked whose login this is. A sign-out
    /// ends it first, by setting this to true, because it holds the login too.
    asking: Option<watch::Sender<bool>>,
    /// The login that was here is not there: since when, and in how many checks
    /// in a row. Codex removes it only to log out, and never while it renews
    /// it. Until that is proved, nothing ends.
    missing: Option<(Instant, u32)>,
    /// It did not say, and is asked again after this.
    ask_after: Option<Instant>,
    /// How long that wait was.
    ask_wait: Duration,
    /// The task of `sign_in` or `asking`.
    codex_task: Option<AbortHandle>,
    /// Counts up whenever the login may have changed. What was read about an
    /// earlier one is then thrown away.
    login: u64,
    leases: Leases,
    /// A Codex may have outlived the sign-out, and can still write the login
    /// back. So whatever appears is removed until the tabs have ended, and
    /// until `sweep_until`.
    sweeping: bool,
    /// For a Codex that is not counted in.
    sweep_until: Option<Instant>,
    /// Deleted, and kept only while `sweeping`, or until the list says so too.
    deleted: bool,
    /// The server does not get to sign it out again before this.
    retry_after: Option<Instant>,
}

impl Entry {
    fn new(record: Record, dir: InstanceDir, found: Found) -> Self {
        let limits = (found == Found::Login).then(|| dir.read_limits()).flatten();
        Self {
            record,
            dir,
            found,
            unsaved: false,
            save_failed: false,
            closing: None,
            sign_in: None,
            failure: None,
            limits,
            fetching_limits: false,
            asking: None,
            missing: None,
            ask_after: None,
            ask_wait: Duration::ZERO,
            codex_task: None,
            login: 0,
            leases: Leases::new(),
            sweeping: false,
            sweep_until: None,
            deleted: false,
            retry_after: None,
        }
    }

    /// The status of a tab that may not start now.
    fn refuses_launch(&self) -> Option<&'static str> {
        if self.deleted {
            Some(MISSING_STATUS)
        } else if let Some(closing) = &self.record.closing {
            Some(closing.what.status())
        } else if self.record.signed_out || self.found != Found::Login {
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
        let unsaved = &mut self.unsaved;
        self.record.sign_in.get_or_insert_with(|| {
            *unsaved = true;
            new_sign_in()
        })
    }

    /// Whether a sign-out would end anything although no login is stored: what
    /// is known about the one that was here, or a tab that may still have it.
    fn outlives_its_file(&self) -> bool {
        !self.record.signed_out && (self.record.knows_login() || !self.leases.is_empty())
    }

    /// Take note of an accepted sign-out or deletion. [`Service::close`] does it.
    fn begin_closing(&mut self, accepted: &Accepted) {
        self.closing = Some(accepted.what);
        self.record.closing = Some(accepted.clone());
        self.unsaved = true;
        self.failure = None;
        self.cancel_all();
    }

    fn login_is_gone(&mut self, found: Found) {
        self.record.forget_login();
        self.unsaved = true;
        self.found = found;
        self.missing = None;
        self.limits = None;
        self.ask_after = None;
        self.ask_wait = Duration::ZERO;
        self.login += 1;
    }

    fn ask_later(&mut self, timings: &Timings) {
        self.ask_wait = timings.next_wait(self.ask_wait);
        self.ask_after = Some(Instant::now() + self.ask_wait);
    }

    /// Codex said whose login is in `file`.
    fn learn(&mut self, account: Option<CodexAccountLabel>, file: Option<LoginFile>) {
        self.record.learn(account, file);
        self.unsaved = true;
        self.ask_after = None;
        self.ask_wait = Duration::ZERO;
    }

    fn report(&self) -> CodexInstanceReport {
        let signed_in = self.found == Found::Login && !self.record.signed_out;
        // The server signs a person who lost access out by what is said here.
        // To open the directory to others must not be a way around that, and
        // neither a file that is missing for a moment.
        let maybe = self.found != Found::NoLogin || self.outlives_its_file();
        CodexInstanceReport {
            instance_id: self.record.id.clone(),
            name: self.record.name.clone(),
            state: match self.found {
                // Written back after a sign-out, and it cannot be removed.
                Found::Login if !signed_in => CodexSignInState::Unknown,
                Found::Login => CodexSignInState::SignedIn,
                Found::NoLogin if maybe => CodexSignInState::Unknown,
                Found::NoLogin => CodexSignInState::SignedOut,
                Found::Open | Found::Elsewhere => CodexSignInState::Unknown,
            },
            signed_in_by: self.record.signed_in_by.filter(|_| maybe),
            signed_in_at: self.record.signed_in_at.clone().filter(|_| maybe),
            account: self.record.account.clone().filter(|_| maybe),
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
    /// There is one, and it is not the one that Codex got.
    Overwritten,
    NotRecorded(ChangeError),
    Codex(CodexError),
}

/// Why a login is still there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NotRemoved {
    /// A directory is a link. Nothing behind it was touched.
    LeadsElsewhere,
    Io(ErrorKind),
}

impl From<std::io::Error> for NotRemoved {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind())
    }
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
            end_hosts: Arc::new(super::hosts::end_on),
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
                waiting_leases: HashMap::new(),
            }),
            events: broadcast::channel(EVENT_CAPACITY).0,
            changed: watch::channel(0).0,
            look_now: Notify::new(),
            processes: Arc::default(),
            saving: tokio::sync::Mutex::new(()),
            removing: tokio::sync::Mutex::new(()),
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
    /// keep their tabs. The daemon then finishes what an earlier one accepted
    /// and did not finish.
    fn load(&self) {
        let in_charge = self.state().in_charge;
        let found = (self.0.settings.storage)().and_then(|storage| {
            if in_charge {
                storage.clean_up();
            }
            let list = storage.list()?;
            Ok((storage, list))
        });
        if let (true, Ok((storage, _))) = (in_charge, &found) {
            if let Some(left_out) = &storage.left_out {
                tracing::warn!(
                    used = %storage.root().display(),
                    left_out = %left_out.display(),
                    "this machine has Codex instances in two places; those left out stay signed in and cannot be used or signed out from APAS"
                );
            }
        }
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
        let mut guard = self.state();
        let state = &mut *guard;
        let mut leases = std::mem::take(&mut state.waiting_leases);
        for entry in state.entries.drain(..) {
            leases.insert(entry.record.id, entry.leases);
        }
        state.storage = storage;
        state.entries = loaded;
        for entry in &mut state.entries {
            entry.leases = leases.remove(&entry.record.id).unwrap_or_default();
        }
        if state.storage.is_err() {
            state.waiting_leases = leases;
        }
        let mut unfinished = Vec::new();
        if in_charge {
            for entry in &mut state.entries {
                if let Some(accepted) = entry.record.closing.clone() {
                    entry.closing = Some(accepted.what);
                    unfinished.push((entry.record.id.clone(), entry.dir.clone(), accepted));
                }
            }
        }
        drop(guard);
        self.changed();
        for (id, dir, accepted) in unfinished {
            tracing::info!(instance_id = %id, "finishing what an earlier daemon began: a Codex instance is signed out or deleted");
            tokio::spawn(self.clone().close(id, dir, accepted, true));
        }
    }

    /// The status of a tab on an instance that is not known here.
    fn not_known(&self) -> &'static str {
        match self.state().storage {
            Ok(_) => MISSING_STATUS,
            // It may well be there.
            Err(_) => UNAVAILABLE_STATUS,
        }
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
            .unwrap_or_else(|| Err(self.not_known()))?;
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
        let mut state = self.state();
        if let Some(leases) = state.waiting_leases.get_mut(instance_id) {
            leases.remove(&lease);
        }
        drop(state);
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
        let _in_order = self.0.saving.lock().await;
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
        // A cancelled one leaves the report at once, and its Codex takes a
        // moment to end. Whoever starts again then is not asked to try twice.
        let ended = |entry: &Entry| {
            let sign_in = entry.sign_in.as_ref();
            !sign_in.is_some_and(|sign_in| *sign_in.cancel.borrow())
        };
        self.wait_until(&id, ended, self.timings().close * 2).await;
        let _nothing_is_removed = self.0.removing.lock().await;
        {
            let (service, id) = (self.clone(), id.clone());
            blocking(move || service.remove_what_came_back(&id)).await;
        }
        let found = self.look_again(&id).await?;
        let (cancel, cancelled) = watch::channel(false);
        let dir = self
            .with(&id, |entry| {
                if entry.closing.is_some() || entry.record.closing.is_some() {
                    return Err(if entry.sweeping {
                        // Its Codex still has the earlier login and could
                        // write it over the new one.
                        "Something that used the earlier login is still ending. Try again in a moment."
                    } else {
                        "This Codex login is being signed out. Try again in a moment."
                    });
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
                if found == Found::Open {
                    return Err("This Codex login's directory is open to others, so it is not used. Sign it out first, which closes the directory.");
                }
                if found == Found::Elsewhere {
                    return Err("This Codex login's directory leads elsewhere or is incomplete, so it is not used. Delete the login and add another.");
                }
                if entry.sweeping || entry.asking.is_some() || entry.outlives_its_file() {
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
        let task = tokio::spawn(self.clone().sign_in(id.clone(), dir, person, cancelled));
        self.with(&id, |entry| entry.codex_task = Some(task.abort_handle()));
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
        self.storage()?;
        let found = self.look_again(&id).await?;
        let accepted = Accepted {
            what: closing,
            requested_by,
        };
        let dir = self
            .with(&id, |entry| {
                if entry.closing.is_some() {
                    return Err("This Codex login is already being signed out.");
                }
                // The server takes this for the end of the login, also in its
                // tabs.
                let nothing_left = found == Found::NoLogin && !entry.outlives_its_file();
                if closing == Closing::SignOut && nothing_left {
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
                entry.begin_closing(&accepted);
                Ok(entry.dir.clone())
            })
            .unwrap_or_else(|| Err("This Codex login no longer exists."))?;
        self.start_closing(&id, dir, accepted).await;
        Ok(id)
    }

    /// Do what [`Entry::begin_closing`] took note of.
    async fn start_closing(&self, id: &str, dir: InstanceDir, accepted: Accepted) {
        self.changed();
        // Before it is accepted, so that it is done also when this daemon ends
        // now. A disk that cannot be written to does not keep a login: then it
        // is done without that.
        self.save(id).await;
        tokio::spawn(self.clone().close(id.to_string(), dir, accepted, false));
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
            if self.take_login_away(&id, &dir).await.is_err() {
                tracing::warn!(instance_id = %id, "an unwanted Codex login could not be removed");
            }
        }
        let found = blocking(move || look(&dir)).await;
        self.with(&id, |entry| entry.login_is_gone(found));
        self.save(&id).await;
        self.with(&id, |entry| {
            entry.sign_in = None;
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
            Ok(()) => match self.confirm(id, dir, &mut server, cancel).await {
                Ok(confirmed) => {
                    self.record_sign_in(id, dir, person, confirmed, cancel)
                        .await
                }
                Err(end) => Err(end),
            },
            Err(end) => Err(end),
        };
        match recorded {
            Ok((login, file)) => {
                // The person is recorded already, so a daemon that ends here
                // still knows whose login it is.
                let known = self.with(id, |entry| entry.record.login_file.is_some());
                let account = if known == Some(true) {
                    None
                } else {
                    tokio::select! {
                        asked = tokio::time::timeout(self.timings().answer, server.account()) => {
                            asked.ok().and_then(Result::ok)
                        }
                        () = cancelled(cancel) => None,
                    }
                };
                if let Some(account) = account {
                    self.with(id, |entry| {
                        if entry.login == login && entry.found == Found::Login {
                            // This Codex may have refreshed the login already.
                            // Then the next check finds another file and asks
                            // once more. So it does without an answer.
                            entry.learn(account, file);
                        }
                    });
                    self.codex_answers();
                    self.changed();
                }
                server.close(self.timings().close).await;
                self.save(id).await;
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

    /// Make sure that the new login is the one that is stored.
    ///
    /// Only after a sign-out: a Codex that was not seen to end can still run
    /// with the earlier login, for as long as it likes, and store that one at
    /// any moment. What it stored before the new login was, that has replaced.
    /// What it stores after the file is looked at here is another file, and
    /// the next check asks whose that is. In between, the Codex that signed in
    /// says from its memory whose login it got, and another one, which reads
    /// the file, whose is there.
    ///
    /// `None` when there is nothing to fear, or when one of them does not say.
    async fn confirm(
        &self,
        id: &str,
        dir: &InstanceDir,
        server: &mut AppServer,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Option<Confirmed>, SignInEnd> {
        if self.with(id, |entry| entry.record.signed_out) != Some(true) {
            return Ok(None);
        }
        let both = async {
            let got = tokio::time::timeout(self.timings().answer, server.account()).await;
            let got = got.ok()?.ok()?;
            let (stored, file) = self.whose_login(dir).await;
            Some((got, stored.ok()?, file?))
        };
        let both = tokio::select! {
            both = both => both,
            () = cancelled(cancel) => return Err(SignInEnd::Cancelled),
        };
        match both {
            Some((got, stored, _)) if !same_account(&got, &stored) => Err(SignInEnd::Overwritten),
            Some((_, account, file)) => Ok(Some(Confirmed { account, file })),
            None => Ok(None),
        }
    }

    /// Note who signed in, first on disk. The number of this login, and the
    /// file it is in, if that is certain.
    async fn record_sign_in(
        &self,
        id: &str,
        dir: &InstanceDir,
        person: Uuid,
        confirmed: Option<Confirmed>,
        cancel: &watch::Receiver<bool>,
    ) -> Result<(u64, Option<LoginFile>), SignInEnd> {
        let (found, file) = {
            let dir = dir.clone();
            blocking(move || {
                // The limits of an earlier login.
                dir.remove_limits();
                look_closely(&dir)
            })
            .await
        };
        if found != Found::Login {
            return Err(SignInEnd::NotStored);
        }
        let _in_order = self.0.saving.lock().await;
        let record = self.with(id, |entry| {
            let mut record = entry.record.clone();
            record.signed_in_by = Some(person);
            record.signed_in_at = Some(super::now());
            record.sign_in = Some(new_sign_in());
            // Whose it is, is open until Codex says so.
            record.account = None;
            record.login_file = None;
            // After a sign-out it is open also which file is the new login's.
            let certain = file.filter(|_| !record.signed_out);
            record.signed_out = false;
            if let Some(Confirmed { account, file }) = confirmed {
                record.learn(account, Some(file));
            }
            // A sign-out that came meanwhile is written down after this.
            (record.closing.is_none()).then_some((record, certain))
        });
        let (record, certain) = record.flatten().ok_or(SignInEnd::Cancelled)?;
        let storage = self.state().storage.clone();
        if let Ok(storage) = storage {
            let record = record.clone();
            blocking(move || storage.save(record))
                .await
                .map_err(SignInEnd::NotRecorded)?;
        }
        let login = self.with(id, |entry| {
            // Under the lock that a cancellation takes: either it came
            // before, or it finds no sign-in to cancel.
            if *cancel.borrow() {
                return None;
            }
            entry.record = record;
            entry.unsaved = false;
            entry.asking = entry.sign_in.take().map(|sign_in| sign_in.cancel);
            entry.found = Found::Login;
            entry.limits = None;
            entry.ask_after = None;
            entry.ask_wait = Duration::ZERO;
            entry.login += 1;
            Some((entry.login, certain))
        });
        self.changed();
        login.flatten().ok_or(SignInEnd::Cancelled)
    }

    // ---- Sign-out and delete -------------------------------------------

    /// Do what was accepted. Every step can be repeated: the next daemon starts
    /// from the beginning when this one ends on the way.
    async fn close(self, id: String, dir: InstanceDir, accepted: Accepted, begun_earlier: bool) {
        let Accepted { what, requested_by } = accepted;
        // No new tab starts any more. Only when the running ones have ended
        // can no Codex write the login back.
        self.end_tabs(&id, what.status()).await;
        let hosts = {
            let end_hosts = self.0.settings.end_hosts.clone();
            let id = id.clone();
            blocking(move || end_hosts(&id)).await
        };
        let quiet = self.wait_until_quiet(&id).await;
        let mut removed = self.take_login_away(&id, &dir).await;
        if removed.is_ok() {
            {
                let dir = dir.clone();
                blocking(move || dir.remove_limits()).await;
            }
            self.with(&id, |entry| {
                entry.record.sign_out();
                entry.login_is_gone(Found::NoLogin);
            });
        }
        if what == Closing::Delete && matches!(removed, Ok(()) | Err(NotRemoved::LeadsElsewhere)) {
            // Links go with the directory, and what they lead to stays.
            let storage = self.state().storage.clone();
            let id = id.clone();
            removed = blocking(move || match storage {
                Ok(storage) => storage.remove(&id).map_err(NotRemoved::from),
                Err(_) => Err(NotRemoved::Io(ErrorKind::NotFound)),
            })
            .await;
        }
        let found = {
            let dir = dir.clone();
            blocking(move || look(&dir)).await
        };
        let failure = removed.err().map(|why| {
            let hostname = self.hostname();
            let kind = match why {
                NotRemoved::LeadsElsewhere => "it leads elsewhere".to_string(),
                NotRemoved::Io(kind) => kind.to_string(),
            };
            tracing::warn!(instance_id = %id, why = %kind, "a Codex instance could not be signed out or deleted");
            match (what, why) {
                (Closing::SignOut, NotRemoved::LeadsElsewhere) => format!(
                    "This Codex login's directory on {hostname} leads elsewhere, so nothing in it was touched. Delete the login instead."
                ),
                (Closing::SignOut, _) => format!(
                    "The stored login could not be removed from {hostname} ({kind}). It is still signed in there."
                ),
                (Closing::Delete, _) => format!(
                    "This Codex login could not be deleted from {hostname} ({kind})."
                ),
            }
        });
        let now = Instant::now();
        self.with(&id, |entry| {
            entry.closing = None;
            match failure {
                Some(message) => {
                    // The person hears of it and can ask again.
                    entry.record.closing = None;
                    entry.found = found;
                    entry.login += 1;
                    entry.sweeping = false;
                    entry.retry_after = Some(now + self.timings().retry);
                    entry.failure = requested_by.map(|requested_by| CodexSignInFailure {
                        requested_by,
                        message,
                    });
                }
                None => {
                    // One that this did not see end can write once more. Of
                    // those that an earlier daemon was ending nothing is known.
                    entry.sweep_until =
                        (hosts > 0 || !quiet || begun_earlier).then(|| now + self.timings().settle);
                    entry.sweeping = !entry.leases.is_empty() || entry.sweep_until.is_some();
                    entry.retry_after = None;
                    entry.deleted = what == Closing::Delete;
                    if !entry.sweeping {
                        entry.record.closing = None;
                    }
                }
            }
            entry.unsaved = true;
        });
        self.changed();
        self.save(&id).await;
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

    /// Whether `is_so` came to be, or the instance is gone, within `limit`.
    async fn wait_until(&self, id: &str, is_so: impl Fn(&Entry) -> bool, limit: Duration) -> bool {
        let mut changes = self.changes();
        let so = async {
            loop {
                changes.mark_unchanged();
                if self.with(id, |entry| is_so(entry)) != Some(false)
                    || changes.changed().await.is_err()
                {
                    return;
                }
            }
        };
        tokio::time::timeout(limit, so).await.is_ok()
    }

    /// Wait for the cancelled private Codex processes to end. They have limits
    /// of their own, and one that keeps none of them is ended here. Whether
    /// that was not necessary.
    async fn wait_until_quiet(&self, id: &str) -> bool {
        if self
            .wait_until(id, Entry::is_quiet, self.timings().quiet)
            .await
        {
            return true;
        }
        tracing::warn!(instance_id = %id, "a private Codex on a Codex instance did not end in time and is ended");
        self.with(id, |entry| {
            if let Some(task) = entry.codex_task.take() {
                // Its Codex ends with it.
                task.abort();
            }
            entry.sign_in = None;
            entry.asking = None;
        });
        self.changed();
        false
    }

    /// Log out through Codex, so that OpenAI hears of it, and then make sure
    /// that the login file is gone. Only the second decides the outcome.
    async fn take_login_away(&self, id: &str, dir: &InstanceDir) -> Result<(), NotRemoved> {
        let prepared = {
            let dir = dir.clone();
            blocking(move || {
                let others_could_write = match dir.access() {
                    Access::Private => false,
                    Access::Open => dir.close_to_others()?,
                    // Never follow a link to someone else's login.
                    Access::Elsewhere => return Err(NotRemoved::LeadsElsewhere),
                    Access::Missing => return Ok((false, false)),
                };
                // Codex does what a configuration in its home says, and
                // follows a login that is a link. So it is not started where
                // somebody else can have put one, and the file goes without it.
                let may_run = !others_could_write && !dir.login_is_a_link();
                Ok((
                    may_run && dir.login_stored(),
                    may_run && app_server::has_background_server(&dir.paths().home),
                ))
            })
            .await
        };
        let (log_out, background_server) = prepared?;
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
        if log_out {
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
            dir.remove_login()?;
            if dir.login_stored() {
                return Err(NotRemoved::Io(ErrorKind::Other));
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
        if self.state().stopping {
            return;
        }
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
            nothing_runs: bool,
            deleted: bool,
        }
        let now = Instant::now();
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
                nothing_runs: entry.leases.is_empty()
                    && entry.sweep_until.is_none_or(|until| until <= now),
                deleted: entry.deleted,
            })
            .collect();
        let service = self.clone();
        let looked = blocking(move || {
            targets
                .into_iter()
                .map(|target| {
                    let mut removed = false;
                    if target.deleted {
                        target.dir.block();
                    } else if target.sweep {
                        // Not through a link.
                        let _ = target.dir.remove_login();
                    } else {
                        let _no_sign_in_begins = service.0.removing.blocking_lock();
                        removed = service.remove_what_came_back(&target.id);
                    }
                    let mut found = look_closely(&target.dir);
                    if removed && found.0 == Found::Login {
                        // Written again at once. It can be removed, so it is
                        // for the next check.
                        found = (Found::NoLogin, None);
                    }
                    (target, found)
                })
                .collect::<Vec<_>>()
        })
        .await;
        for (target, (found, file)) in looked {
            if target.sweep && target.nothing_runs {
                // It had ended before that last removal, so nothing comes
                // back now, and what was accepted is done.
                self.with(&target.id, |entry| {
                    entry.sweeping = false;
                    entry.sweep_until = None;
                    entry.record.closing = None;
                    entry.unsaved = true;
                    entry.found = found;
                });
                self.changed();
            } else if target.sweep {
                let status = if target.deleted {
                    MISSING_STATUS
                } else {
                    SIGNED_OUT_STATUS
                };
                self.tell_tabs(&target.id, status);
            } else if !target.deleted {
                self.apply(&target.id, &target.dir, target.login, found, file)
                    .await;
            }
            // Also what could not be saved earlier.
            if self.with(&target.id, |entry| entry.unsaved) == Some(true) {
                self.save(&target.id).await;
            }
        }
    }

    /// Remove a login that appeared after a sign-out through APAS. Something
    /// that still runs wrote it back, or somebody signed in there by hand; the
    /// two look the same. Whether there was one. Blocking, and only while
    /// holding `removing`.
    fn remove_what_came_back(&self, id: &str) -> bool {
        let dir = self.with(id, |entry| {
            let nobody_signs_in = entry.sign_in.is_none() && entry.closing.is_none();
            (entry.record.signed_out && nobody_signs_in).then(|| entry.dir.clone())
        });
        let removed = dir
            .flatten()
            .is_some_and(|dir| dir.login_stored() && dir.remove_login().is_ok());
        if removed {
            tracing::warn!(instance_id = %id, "a login appeared on a signed-out Codex instance without a sign-in through APAS and was removed");
        }
        removed
    }

    async fn apply(
        &self,
        id: &str,
        dir: &InstanceDir,
        login: u64,
        found: Found,
        file: Option<LoginFile>,
    ) {
        enum Next {
            Nothing,
            /// Whether the login, missing since then, was logged out.
            AskWhetherGone(Instant),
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
                if found != Found::NoLogin && entry.missing.take().is_some() {
                    entry.ask_after = None;
                }
                match found {
                    // Never signed in, or signed out already.
                    Found::NoLogin if !entry.outlives_its_file() => Next::Nothing,
                    Found::NoLogin => {
                        let now = Instant::now();
                        let (since, checks) = entry.missing.unwrap_or_else(|| {
                            tracing::info!(instance_id = %id, "a Codex instance's login is missing");
                            // What was open before is another question.
                            entry.ask_after = None;
                            entry.ask_wait = Duration::ZERO;
                            (now, 0)
                        });
                        entry.missing = Some((since, checks + 1));
                        // A check can also come early.
                        let long_enough = checks + 1 >= MISSING_CHECKS
                            && now.duration_since(since) >= self.timings().check;
                        let not_yet = entry.ask_after.is_some_and(|at| now < at);
                        if !long_enough || not_yet || entry.asking.is_some() {
                            return Next::Nothing;
                        }
                        entry.asking = Some(asking);
                        Next::AskWhetherGone(since)
                    }
                    Found::Open | Found::Elsewhere => {
                        if before != found {
                            tracing::warn!(instance_id = %id, "a Codex instance's directory is not private and is not used");
                        }
                        Next::Nothing
                    }
                    // It came back after a sign-out and cannot be removed.
                    Found::Login if entry.record.signed_out => {
                        if before != found {
                            tracing::warn!(instance_id = %id, "a login is on a signed-out Codex instance and cannot be removed; it is not used");
                        }
                        Next::Nothing
                    }
                    Found::Login => {
                        if entry.asking.is_some() || file.is_none() {
                            return Next::Nothing;
                        }
                        if !entry.record.knows_login() {
                            // Someone signed in inside a tab. Nobody knows who.
                            entry.which_sign_in();
                        }
                        // Another file is the same login after Codex refreshed
                        // it, which it does every few days, or somebody
                        // else's. Only Codex can tell. Until it does, the list
                        // has the earlier file, so the next daemon asks too.
                        let answered = entry.record.login_file == file;
                        let not_yet = entry.ask_after.is_some_and(|at| Instant::now() < at);
                        if answered || not_yet {
                            return Next::Nothing;
                        }
                        entry.asking = Some(asking);
                        Next::AskAccount
                    }
                }
            })
            .unwrap_or(Next::Nothing);
        if changed {
            self.changed();
        }
        match next {
            Next::Nothing => {}
            Next::AskWhetherGone(since) => {
                let task = tokio::spawn(self.clone().ask_whether_gone(
                    id.to_string(),
                    dir.clone(),
                    since,
                    cancel,
                ));
                self.with(id, |entry| entry.codex_task = Some(task.abort_handle()));
            }
            Next::AskAccount => {
                let task = tokio::spawn(self.clone().ask_account(
                    id.to_string(),
                    dir.clone(),
                    login,
                    cancel,
                ));
                self.with(id, |entry| entry.codex_task = Some(task.abort_handle()));
            }
        }
    }

    /// Whether a login that is missing was logged out, by Codex's own `/logout`
    /// in a tab. That ends it for every tab of the instance, like a sign-out
    /// through APAS: the others still have it in memory and could store it
    /// again.
    ///
    /// Only this proves it: Codex runs, needs a login and says that it has none,
    /// and the file is still missing after that. Codex says the same of a file
    /// that is there and that it cannot read. Without a proof it is asked again
    /// later, for as long as the file is missing.
    async fn ask_whether_gone(
        self,
        id: String,
        dir: InstanceDir,
        since: Instant,
        mut cancel: watch::Receiver<bool>,
    ) {
        let ask = async {
            let mut server = self.start_codex(&dir).await?;
            let nobody = server.nobody_is_signed_in().await;
            server.close(self.timings().close).await;
            nobody
        };
        let asked = tokio::select! {
            asked = tokio::time::timeout(self.timings().answer, ask) => {
                Some(asked.unwrap_or(Err(CodexError::NoAnswer)))
            }
            () = cancelled(&mut cancel) => None,
        };
        // Nothing is concluded from a Codex that was not allowed to answer.
        let ended_by_us = *cancel.borrow() || self.0.processes.on_hold();
        let asked = asked.filter(|_| !ended_by_us);
        let still_missing = {
            let dir = dir.clone();
            blocking(move || look(&dir) == Found::NoLogin).await
        };
        let accepted = Accepted {
            what: Closing::SignOut,
            requested_by: None,
        };
        let logged_out = self
            .with(&id, |entry| {
                entry.asking = None;
                let same_time = entry.missing.is_some_and(|(at, _)| at == since);
                if asked.is_none() || !same_time || entry.closing.is_some() {
                    return false;
                }
                let proved = matches!(asked, Some(Ok(true))) && still_missing;
                if proved {
                    entry.begin_closing(&accepted);
                } else {
                    entry.ask_later(self.timings());
                }
                proved
            })
            .unwrap_or(false);
        if logged_out {
            self.codex_answers();
            tracing::info!(instance_id = %id, "a Codex instance was logged out without APAS; it is signed out in all its tabs");
            self.start_closing(&id, dir, accepted).await;
        } else {
            self.changed();
        }
    }

    /// Ask a Codex of its own whose login is stored in `dir`, and for which
    /// file that is the answer. No file when the login is gone meanwhile.
    async fn whose_login(
        &self,
        dir: &InstanceDir,
    ) -> (
        Result<Option<CodexAccountLabel>, CodexError>,
        Option<LoginFile>,
    ) {
        let file_now = || {
            let dir = dir.clone();
            blocking(move || look_closely(&dir).1)
        };
        // The answer is for a file that is the same before and after it: this
        // Codex may refresh the login, and a tab may be signing in.
        let mut before = file_now().await;
        for attempt in 1.. {
            let asked = async {
                let mut server = self.start_codex(dir).await?;
                let account = server.account().await?;
                Ok::<_, CodexError>((server, account))
            };
            let account = match tokio::time::timeout(self.timings().answer, asked).await {
                Ok(Ok((server, account))) => {
                    server.close(self.timings().close).await;
                    account
                }
                Ok(Err(error)) => return (Err(error), before),
                Err(_) => break,
            };
            let after = file_now().await;
            if before == after || attempt == ACCOUNT_ATTEMPTS {
                return (Ok(account), after);
            }
            before = after;
            tokio::time::sleep(self.timings().check).await;
        }
        (Err(CodexError::NoAnswer), before)
    }

    /// Ask Codex whose login this is. Only an answer changes what is known: a
    /// Codex that is being updated, or is too old for the question, says
    /// nothing about the login. It is then asked again later.
    async fn ask_account(
        self,
        id: String,
        dir: InstanceDir,
        login: u64,
        mut cancel: watch::Receiver<bool>,
    ) {
        enum Outcome {
            Open,
            Same,
            /// Somebody else signed in inside a tab.
            Another,
            /// The login that was signed out here is back, over the one of
            /// this person.
            BroughtBack(Option<Uuid>),
        }
        let asked = tokio::select! {
            asked = self.whose_login(&dir) => Some(asked),
            () = cancelled(&mut cancel) => None,
        };
        // Nothing is concluded from a Codex that was not allowed to answer.
        let ended_by_us = *cancel.borrow() || self.0.processes.on_hold();
        let asked = asked.filter(|_| !ended_by_us);
        if let Some((Err(error), _)) = &asked {
            tracing::info!(instance_id = %id, kind = error.kind(), "Codex did not say whose login this is; it is asked again");
        }
        let outcome = self
            .with(&id, |entry| {
                entry.asking = None;
                let (Some((answer, file)), true) = (asked, entry.login == login) else {
                    return Outcome::Open;
                };
                let (Ok(account), Some(file)) = (answer, file) else {
                    entry.ask_later(self.timings());
                    return Outcome::Open;
                };
                let record = &entry.record;
                // Before the first answer there is nothing to compare with.
                // The login is then the one that was found or made here.
                let known = record.account.is_some() || record.login_file.is_some();
                if !known || same_account(&record.account, &account) {
                    entry.learn(account, Some(file));
                    return Outcome::Same;
                }
                // The new login's file was never certain, or it is one that
                // was signed out.
                let brought_back = record.login_file.is_none()
                    || account
                        .as_ref()
                        .is_some_and(|account| record.was_signed_out(account));
                if brought_back {
                    let person = record.signed_in_by;
                    // Should the sign-out that follows not begin.
                    entry.ask_later(self.timings());
                    return Outcome::BroughtBack(person);
                }
                entry.record.forget_login();
                entry.which_sign_in();
                entry.limits = None;
                entry.login += 1;
                entry.learn(account, Some(file));
                Outcome::Another
            })
            .unwrap_or(Outcome::Open);
        self.changed();
        match outcome {
            Outcome::Open => {}
            Outcome::Same => self.codex_answers(),
            Outcome::Another => {
                self.codex_answers();
                tracing::info!(instance_id = %id, "another login than before is in a Codex instance; nobody knows who signed in");
                blocking(move || dir.remove_limits()).await;
            }
            Outcome::BroughtBack(person) => {
                tracing::warn!(instance_id = %id, "a login that was signed out is back on a Codex instance; it is signed out again");
                let begun = self.begin_closing(id.clone(), Closing::SignOut, None).await;
                if let (Ok(_), Some(requested_by)) = (begun, person) {
                    self.with(&id, |entry| {
                        entry.failure = Some(CodexSignInFailure {
                            requested_by,
                            message: BROUGHT_BACK.into(),
                        });
                    });
                    self.changed();
                }
            }
        }
        self.save(&id).await;
    }

    /// Codex works, so what it did not say about other logins is asked at the
    /// next check.
    fn codex_answers(&self) {
        for entry in &mut self.state().entries {
            entry.ask_after = None;
        }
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

    /// Write an entry down as it is now, or take it off the list when its
    /// instance is deleted and nothing of it runs any more. What fails is
    /// tried again at the next check.
    async fn save(&self, id: &str) {
        let _in_order = self.0.saving.lock().await;
        let now = self.with(id, |entry| {
            let over = entry.deleted && !entry.sweeping;
            (entry.record.clone(), over)
        });
        // Test instances have no list.
        let (Some((record, over)), Ok(storage)) = (now, self.state().storage.clone()) else {
            return;
        };
        let saved = {
            let record = record.clone();
            blocking(move || {
                if over {
                    storage.take_off(&record.id)
                } else {
                    storage.save(record)
                }
            })
            .await
        };
        if over && saved.is_ok() {
            self.state().entries.retain(|entry| entry.record.id != id);
            return;
        }
        let news = self.with(id, |entry| {
            entry.unsaved = saved.is_err() || entry.record != record;
            let failed_before = std::mem::replace(&mut entry.save_failed, saved.is_err());
            saved.is_err() && !failed_before
        });
        if let (Some(true), Err(ChangeError::Io(kind))) = (news, &saved) {
            tracing::warn!(instance_id = %id, %kind, "the list of Codex instances could not be saved; it is tried again");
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
            SignInEnd::Overwritten => BROUGHT_BACK.into(),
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
            Self::Overwritten => "overwritten",
            Self::NotRecorded(_) => "not_recorded",
            Self::Codex(error) => error.kind(),
        }
    }
}

#[cfg(test)]
impl Service {
    /// As if a private Codex ran that ends for nothing.
    pub(super) fn never_quiet_for_test(&self, id: &str) {
        self.with(id, |entry| entry.asking = Some(watch::channel(false).0));
    }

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
            entry.record.sign_out();
            entry.login_is_gone(Found::NoLogin);
        });
        self.tell_tabs(id, status);
        self.changed();
    }

    pub(super) fn sign_in_for_test(&self, id: &str) {
        self.with(id, |entry| {
            entry.found = look(&entry.dir);
            entry.record.sign_in = Some(new_sign_in());
            entry.record.signed_out = false;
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
