//! For tests, in this module and in others.
//!
//! [`TestInstance`] is an instance that the functions of `codex_instances`
//! know, so that code which launches tabs can be tested against them. The
//! stand-in Codex is in `tests`.

use std::sync::Arc;

use tempfile::TempDir;
use uuid::Uuid;

use super::service::{Service, Settings, Timings};
use super::storage::{InstanceDir, Record, Unavailable};
use super::CodexInstancePaths;

/// The service that tests see in place of this user's own: no storage, no
/// Codex to run, and only the instances that tests put in it.
pub(super) fn empty_service() -> Service {
    let service = Service::new(Settings {
        hostname: "test-host".into(),
        storage: Box::new(|| Err(Unavailable::NoPrivateStorage)),
        program: Arc::new(|| None),
        usage_url: "http://127.0.0.1:9/".into(),
        timings: Timings::default(),
    });
    // Otherwise each question would load the (empty) list again.
    service.in_charge_for_test();
    service
}

/// A Codex instance of this machine in a temporary directory, with a random
/// id. It is gone when this is dropped. Tests that run at the same time do not
/// see each other's, except that `subscribe` delivers every test's events:
/// compare the instance id.
///
/// ```ignore
/// let instance = TestInstance::signed_in();
/// let (paths, lease) = codex_instances::begin_launch(&instance.id, project, 7).unwrap();
/// assert_eq!(paths, instance.paths);
/// instance.sign_out(); // the event is sent, and launches are refused
/// drop(lease); // the tab's process ended
/// assert_eq!(instance.running_tabs(), 0);
/// ```
pub(crate) struct TestInstance {
    pub id: String,
    pub paths: CodexInstancePaths,
    _directory: TempDir,
}

impl TestInstance {
    pub fn signed_in() -> Self {
        let instance = Self::signed_out();
        instance.sign_in();
        instance
    }

    pub fn signed_out() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let dir = InstanceDir::at(directory.path().canonicalize().unwrap().join(&id));
        dir.create().unwrap();
        let paths = dir.paths();
        super::service().insert_for_test(
            Record {
                id: id.clone(),
                name: format!("Test {id}"),
                created_at: super::now(),
                signed_in_by: None,
                signed_in_at: None,
                account: None,
            },
            dir,
        );
        Self {
            id,
            paths,
            _directory: directory,
        }
    }

    /// Store a login. It is no real one.
    pub fn sign_in(&self) {
        std::fs::write(self.paths.home.join("auth.json"), "{}").unwrap();
        super::service().look_for_test(&self.id);
    }

    /// What a tab sees of a sign-out: its launch is refused, and the event
    /// that ends it is sent.
    pub fn sign_out(&self) {
        super::service().close_for_test(&self.id, false);
    }

    /// The same for a deletion.
    pub fn delete(&self) {
        super::service().close_for_test(&self.id, true);
    }

    /// How many tabs are counted in.
    pub fn running_tabs(&self) -> usize {
        super::service().running_tabs(&self.id)
    }
}

impl Drop for TestInstance {
    fn drop(&mut self) {
        super::service().remove_for_test(&self.id);
    }
}
