//! This machine's named Codex instances: the one in-process place that knows
//! which exist, where their Codex homes are, and which tabs run on them.
//!
//! The daemon changes the instances, and the projects, which run inside the
//! daemon, launch tabs on them. Both sides meet here and nowhere else, so that
//! a sign-out can end every tab on an instance before its login is removed.
//! The wire contract is `shared::codex_instances`; the design record is
//! `openspec/changes/add-named-codex-instances/` (Decision 7).
//!
//! - `storage` keeps the list and the directories.
//! - `app_server` talks to Codex. No other file knows its messages.
//! - `service` holds the state and does what the server asks for.
//! - `hosts` ends pane hosts that no project has taken over.
//! - `link` is one connection's reports and answers.
//! - `environment` keeps an instance tab's environment out of other processes.
//!
//! **Nothing here logs a name, an email, a code, a link or Codex's own text.**
//! Log lines carry instance ids.

mod app_server;
mod environment;
mod hosts;
mod link;
mod service;
mod storage;
#[cfg(test)]
pub(crate) mod testing;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::PathBuf;
use std::sync::OnceLock;

use tokio::sync::broadcast;
use uuid::Uuid;

pub(crate) use environment::leave_inherited_instance;
pub(crate) use link::Link;
pub(crate) use service::Service;

/// The status of a tab whose instance is signed out. The tab stays, with its
/// history, and resumes when its agent is rebooted after a new sign-in.
pub const SIGNED_OUT_STATUS: &str =
    "This tab's Codex instance is signed out. Sign in to it, then reboot this tab's agent.";

/// The status of a tab whose instance is not on this machine: deleted, or
/// never here. The tab can only be closed.
pub const MISSING_STATUS: &str = "This tab's Codex instance no longer exists on this machine. Close this tab and open a new one.";

/// The status of a tab when nobody can say how its instance is, because the
/// machine's list cannot be read. Nothing is lost, so it must not say so.
pub const UNAVAILABLE_STATUS: &str = "This tab's Codex instance cannot be used now, because the list of instances on this machine cannot be read. Once it can be read again, reboot this tab's agent.";

/// The directories a tab on an instance runs with, both canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodexInstancePaths {
    /// `CODEX_HOME`.
    pub home: PathBuf,
    /// `CODEX_SQLITE_HOME`.
    pub sqlite: PathBuf,
}

/// Held while a tab's process lives. Dropping it counts the tab out of its
/// instance, which a sign-out waits for.
#[must_use = "dropping the lease counts the tab out while its process still runs"]
pub struct TabLease {
    service: Service,
    instance_id: String,
    lease: u64,
    sign_in: String,
}

impl TabLease {
    /// Which login this tab was let onto: a random text, made anew whenever
    /// the instance is signed in to and kept while Codex only refreshes that
    /// login, also across daemon restarts. A process that was started under
    /// another one holds a login that is gone, and may not be taken over.
    ///
    /// It says nothing about the login or its person. It is for this machine
    /// alone: do not send or log it.
    pub fn sign_in(&self) -> &str {
        &self.sign_in
    }
}

// Not derived, so that no log line gets the text above.
impl fmt::Debug for TabLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TabLease")
            .field("instance_id", &self.instance_id)
            .field("lease", &self.lease)
            .finish_non_exhaustive()
    }
}

impl Drop for TabLease {
    fn drop(&mut self) {
        self.service.tab_ended(&self.instance_id, self.lease);
    }
}

/// What a project's runtime is told about instances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceEvent {
    /// The instance's login is going away. End its terminals on this machine
    /// and report them as exited with `status`, [`SIGNED_OUT_STATUS`] or
    /// [`MISSING_STATUS`].
    ///
    /// It is sent again every few seconds while a tab is still counted in, so
    /// that a tab whose start was under way at the first one is ended too.
    Ended {
        instance_id: String,
        status: &'static str,
    },
}

/// Counts a tab in on an instance and says where it runs. Call it before every
/// start of a tab's process, and for a process that is adopted, and keep the
/// lease with the terminal's handle.
///
/// The error is the tab's status, [`SIGNED_OUT_STATUS`], [`MISSING_STATUS`] or
/// [`UNAVAILABLE_STATUS`].
/// The tab then does not start, and never falls back to the Default login.
pub fn begin_launch(
    instance_id: &str,
    project_id: Uuid,
    pane_id: u32,
) -> Result<(CodexInstancePaths, TabLease), String> {
    service().begin_launch(instance_id, project_id, pane_id)
}

/// Where an instance of this machine keeps its files, signed in or not, for
/// looking up conversations. `None` when it is not on this machine.
pub fn paths(instance_id: &str) -> Option<CodexInstancePaths> {
    service().paths(instance_id)
}

/// Whether the instance is on this machine and signed in.
pub fn is_usable(instance_id: &str) -> bool {
    service().is_usable(instance_id)
}

/// Events from now on, so subscribe before the first launch. The sender lives as
/// long as the process: a receiver is never closed. One that reports `Lagged`
/// missed events and must ask [`is_usable`] about each of its tabs.
pub fn subscribe() -> broadcast::Receiver<InstanceEvent> {
    service().subscribe()
}

/// Take charge of this machine's instances, as its daemon. Call it before any
/// project starts, so that no tab finds an earlier daemon's leftovers.
pub(crate) fn start() -> Service {
    let service = service();
    service.take_charge();
    service.clone()
}

/// End every Codex process this module started, and let none start until the
/// result is dropped. For the moment before an `exec`, which runs no
/// destructor and would leave them to nobody.
#[must_use]
pub(crate) fn end_processes() -> impl Drop {
    service().end_processes()
}

/// One per process. Until [`start`], and so in a project run on its own with
/// `apas --headless`, it only reads what the daemon stored.
fn service() -> &'static Service {
    static SERVICE: OnceLock<Service> = OnceLock::new();
    SERVICE.get_or_init(|| {
        #[cfg(not(test))]
        return Service::for_this_machine();
        // Tests share one process and must not find this user's real
        // instances. `testing` puts instances here.
        #[cfg(test)]
        return testing::empty_service();
    })
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}
