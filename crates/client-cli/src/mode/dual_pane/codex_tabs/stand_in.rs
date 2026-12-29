//! Stand-in Codex instances for this crate's tab tests, in a temporary
//! directory the test owns. Nothing here reads or makes a login.

use super::*;
use std::sync::{Condvar, LazyLock, Mutex as StdMutex};

#[derive(Clone)]
struct Entry {
    paths: CodexInstancePaths,
    status: Option<&'static str>,
    /// Becomes `status` as soon as one more tab has started.
    status_after_launch: Option<&'static str>,
}

pub(crate) const EVENT_CAPACITY: usize = 16;

static INSTANCES: LazyLock<StdMutex<HashMap<String, Entry>>> = LazyLock::new(Default::default);
static EVENTS: LazyLock<broadcast::Sender<InstanceEvent>> =
    LazyLock::new(|| broadcast::channel(EVENT_CAPACITY).0);
type Leases = Arc<(StdMutex<HashMap<String, usize>>, Condvar)>;
static LEASES: LazyLock<Leases> = LazyLock::new(Default::default);

struct Lease(String);

impl Drop for Lease {
    fn drop(&mut self) {
        let (leases, changed) = &**LEASES;
        if let Some(count) = leases.lock().unwrap().get_mut(&self.0) {
            *count -= 1;
        }
        changed.notify_all();
    }
}

/// One usable instance under `root`, gone when dropped.
pub(crate) struct StandIn {
    pub(crate) id: String,
    pub(crate) paths: CodexInstancePaths,
}

impl StandIn {
    pub(crate) fn new(root: &Path) -> Self {
        let id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let paths = CodexInstancePaths {
            home: root.join(&id).join("home"),
            sqlite: root.join(&id).join("sqlite"),
        };
        std::fs::create_dir_all(&paths.home).unwrap();
        std::fs::create_dir_all(&paths.sqlite).unwrap();
        INSTANCES.lock().unwrap().insert(
            id.clone(),
            Entry {
                paths: paths.clone(),
                status: None,
                status_after_launch: None,
            },
        );
        Self { id, paths }
    }

    fn change(&self, change: impl FnOnce(&mut Entry)) {
        change(INSTANCES.lock().unwrap().get_mut(&self.id).unwrap());
    }

    /// Refuse new launches, as the first step of a sign-out, without the event.
    pub(crate) fn refuse(&self, status: &'static str) {
        self.change(|entry| entry.status = Some(status));
    }

    /// The same, right after the next launch has been let in.
    pub(crate) fn refuse_after_next_launch(&self, status: &'static str) {
        self.change(|entry| entry.status_after_launch = Some(status));
    }

    pub(crate) fn sign_in(&self) {
        self.change(|entry| entry.status = None);
    }

    pub(crate) fn end(&self, status: &'static str) {
        self.refuse(status);
        announce(&self.id, status);
    }

    pub(crate) fn leases(&self) -> usize {
        *LEASES.0.lock().unwrap().get(&self.id).unwrap_or(&0)
    }

    /// Wait for the tabs, as a sign-out does.
    pub(crate) fn wait_until_free(&self, limit: Duration) -> bool {
        let (leases, changed) = &**LEASES;
        let (_still_running, result) = changed
            .wait_timeout_while(leases.lock().unwrap(), limit, |leases| {
                *leases.get(&self.id).unwrap_or(&0) > 0
            })
            .unwrap();
        !result.timed_out()
    }
}

/// Send the event alone. Every receiver of this process gets it.
pub(crate) fn announce(instance_id: &str, status: &'static str) {
    let _ = EVENTS.send(InstanceEvent::Ended {
        instance_id: instance_id.to_string(),
        status,
    });
}

impl Drop for StandIn {
    fn drop(&mut self) {
        if let Ok(mut instances) = INSTANCES.lock() {
            instances.remove(&self.id);
        }
    }
}

pub(super) fn begin_launch(
    instance_id: &str,
) -> Option<Result<(CodexInstancePaths, CodexInstanceTab), String>> {
    let entry = {
        let mut instances = INSTANCES.lock().unwrap();
        let entry = instances.get_mut(instance_id)?;
        if let Some(status) = entry.status {
            return Some(Err(status.to_string()));
        }
        entry.status = entry.status_after_launch.take();
        entry.clone()
    };
    *LEASES
        .0
        .lock()
        .unwrap()
        .entry(instance_id.to_string())
        .or_default() += 1;
    let lease = Box::new(Lease(instance_id.to_string()));
    Some(Ok((
        entry.paths,
        CodexInstanceTab::new(instance_id, "one sign-in", lease),
    )))
}

pub(super) fn paths(instance_id: &str) -> Option<CodexInstancePaths> {
    Some(INSTANCES.lock().unwrap().get(instance_id)?.paths.clone())
}

pub(super) fn subscribe() -> broadcast::Receiver<InstanceEvent> {
    EVENTS.subscribe()
}
