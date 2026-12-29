//! Pane hosts that run Codex on an instance whose login goes away.
//!
//! A project ends the terminals it has. One that no project has taken over
//! yet, after the daemon was replaced or stopped, is nobody's, and its Codex
//! would go on with the login until its host's lease runs out.

use std::fs;
use std::path::{Path, PathBuf};

/// End them. How many were running.
#[cfg(not(test))]
pub(super) fn end_on(instance_id: &str) -> usize {
    match crate::pane_host::runtime_root() {
        Ok(root) => end_under(&root, instance_id),
        Err(_) => 0,
    }
}

/// `root` has a directory for each project, with one for each host in it.
fn end_under(root: &Path, instance_id: &str) -> usize {
    let mut running = 0;
    for host in inside(root).iter().flat_map(|project| inside(project)) {
        let Ok(descriptor) = crate::pane_host::read_descriptor(&host.join("runtime.json")) else {
            continue;
        };
        if descriptor.codex_instance.as_deref() != Some(instance_id) {
            continue;
        }
        // The rest is what an ended one has not cleared away yet.
        if crate::pane_host::runtime_is_live(&descriptor) {
            running += 1;
            tracing::info!(
                %instance_id,
                pane_id = descriptor.pane_id,
                runtime_id = %descriptor.runtime_id,
                "ending a pane host on a Codex instance that no tab has taken over"
            );
        }
        if let Err(error) = crate::pane_host::terminate_tmux_host(&descriptor) {
            tracing::warn!(%instance_id, pane_id = descriptor.pane_id, %error, "it did not end");
        }
    }
    running
}

fn inside(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|entry| entry.path()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane_host::{self, CodexLogin, RuntimeDescriptor, HOST_PROTOCOL_VERSION};
    use std::process::Command;
    use uuid::Uuid;

    /// A tmux session in place of a pane host, in a server for this test.
    struct Host(RuntimeDescriptor);

    impl Host {
        fn tmux(&self, args: &[&str]) -> bool {
            let socket = pane_host::tmux_socket_name(self.0.project_id);
            let done = Command::new("tmux")
                .args(["-L", &socket])
                .args(args)
                .output();
            done.unwrap().status.success()
        }
    }

    impl Drop for Host {
        fn drop(&mut self) {
            self.tmux(&["kill-server"]);
        }
    }

    #[test]
    fn a_host_on_the_instance_is_ended_and_no_other() {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("skipped: there is no tmux here");
            return;
        }
        crate::project::test_support::with_isolated_config(|| {
            let runtime = tempfile::tempdir().unwrap();
            let before = std::env::var_os("XDG_RUNTIME_DIR");
            std::env::set_var("XDG_RUNTIME_DIR", runtime.path());
            let id = "0123456789ab";
            let kinds = [
                (Some(id), true),
                // Its session is over already.
                (Some(id), false),
                (Some("ba9876543210"), true),
                (None, true),
            ];
            let hosts = kinds.map(|(instance, runs)| {
                let (project_id, runtime_id) = (Uuid::new_v4(), Uuid::new_v4());
                let paths = pane_host::runtime_paths(project_id, 7, runtime_id).unwrap();
                let login = instance.map(|instance| CodexLogin {
                    instance,
                    sign_in: "a sign-in",
                });
                let host = Host(RuntimeDescriptor {
                    protocol_version: HOST_PROTOCOL_VERSION,
                    project_id,
                    pane_id: 7,
                    runtime_id,
                    instance_id: Uuid::new_v4(),
                    owner_uid: unsafe { libc::getuid() },
                    controller_generation: 1,
                    controller_id: None,
                    session_name: pane_host::host_session_name(7, runtime_id, login),
                    socket_path: paths.socket.clone(),
                    credential_path: paths.credential.clone(),
                    created_at_unix_ms: 0,
                    // Read from the name.
                    codex_instance: None,
                });
                pane_host::write_descriptor(&paths.descriptor, &host.0).unwrap();
                if runs {
                    assert!(host.tmux(&[
                        "new-session",
                        "-d",
                        "-s",
                        &host.0.session_name,
                        "sleep 60"
                    ]));
                }
                host
            });

            let root = pane_host::runtime_root().unwrap();
            let ended = end_under(&root, id);
            let running = hosts
                .each_ref()
                .map(|host| host.tmux(&["has-session", "-t", &host.0.session_name]));
            let left = hosts
                .each_ref()
                .map(|host| host.0.socket_path.parent().unwrap().exists());
            let again = end_under(&root, id);
            match before {
                Some(before) => std::env::set_var("XDG_RUNTIME_DIR", before),
                None => std::env::remove_var("XDG_RUNTIME_DIR"),
            }
            assert_eq!(ended, 1);
            assert_eq!(running, [false, false, true, true]);
            assert_eq!(left, running, "nothing of an ended one stays");
            assert_eq!(again, 0);
        });
    }
}
