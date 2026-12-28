//! This machine's named Codex instances: the one in-process place that knows
//! which exist, where their Codex homes are, and which tabs run on them.
//!
//! The daemon changes the instances, and the projects, which run inside the
//! daemon, launch tabs on them. Both sides meet here and nowhere else, so that
//! a sign-out can end every tab on an instance before its login is removed.
//! The wire contract is `shared::codex_instances`; the design record is
//! `openspec/changes/add-named-codex-instances/` (Decision 7).
//!
//! **This is the skeleton of the contract.** No instance exists yet: every
//! launch on one is refused, and nothing here reads or writes a file.

// Nothing calls this module until tabs and the daemon do.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::OnceLock;

use tokio::sync::broadcast;
use uuid::Uuid;

/// The status of a tab whose instance is signed out. The tab stays, with its
/// history, and resumes when its agent is rebooted after a new sign-in.
pub const SIGNED_OUT_STATUS: &str =
    "This tab's Codex instance is signed out. Sign in to it, then reboot this tab's agent.";

/// The status of a tab whose instance is not on this machine: deleted, or
/// never here. The tab can only be closed.
pub const MISSING_STATUS: &str = "This tab's Codex instance no longer exists on this machine. Close this tab and open a new one.";

/// How many events a slow project may fall behind before it misses one.
const EVENT_CAPACITY: usize = 64;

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
#[derive(Debug)]
#[must_use = "dropping the lease counts the tab out while its process still runs"]
pub struct TabLease {
    _private: (),
}

/// What a project's runtime is told about instances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceEvent {
    /// The instance's login is going away. End its terminals on this machine
    /// and report them as exited with `status`, one of the two texts above.
    Ended {
        instance_id: String,
        status: &'static str,
    },
}

/// Counts a tab in on an instance and says where it runs. Call it before every
/// start of a tab's process, and for a process that is adopted, and keep the
/// lease with the terminal's handle.
///
/// The error is the tab's status, [`SIGNED_OUT_STATUS`] or [`MISSING_STATUS`].
/// The tab then does not start, and never falls back to the Default login.
pub fn begin_launch(
    _instance_id: &str,
    _project_id: Uuid,
    _pane_id: u32,
) -> Result<(CodexInstancePaths, TabLease), String> {
    Err(MISSING_STATUS.to_string())
}

/// Where an instance of this machine keeps its files, signed in or not, for
/// looking up conversations. `None` when it is not on this machine.
pub fn paths(_instance_id: &str) -> Option<CodexInstancePaths> {
    None
}

/// Whether the instance is on this machine and signed in.
pub fn is_usable(_instance_id: &str) -> bool {
    false
}

/// Events from now on, so subscribe before the first launch. The sender lives as
/// long as the process: a receiver is never closed. One that reports `Lagged`
/// missed events and must ask [`is_usable`] about each of its tabs.
pub fn subscribe() -> broadcast::Receiver<InstanceEvent> {
    events().subscribe()
}

fn events() -> &'static broadcast::Sender<InstanceEvent> {
    static EVENTS: OnceLock<broadcast::Sender<InstanceEvent>> = OnceLock::new();
    EVENTS.get_or_init(|| broadcast::channel(EVENT_CAPACITY).0)
}
