//! Codex tabs that run on a named Codex instance: a login and a Codex home of
//! its own on this machine, instead of the machine's Default login.
//!
//! One rule holds everywhere here. Such a tab runs on its own instance or not
//! at all: it is never started on, resumed from or looked up in the Default
//! login's home, because that would spend a login nobody chose. A tab without
//! an instance is on the Default login and is none of this module's business.
//!
//! `crate::codex_instances` knows the instances. The design record is
//! `openspec/changes/add-named-codex-instances/`.

use super::*;
use crate::codex_instances::{CodexInstancePaths, InstanceEvent};
use crate::terminal_pane::{CodexInstanceTab, CODEX_HOME_ENV};
use crate::transcript::CodexHome;
use tokio::sync::broadcast;

/// Variables with which Codex would use another login than the stored one. An
/// empty value counts as unset.
const CODEX_LOGIN_OVERRIDES: [&str; 2] = ["CODEX_ACCESS_TOKEN", "CODEX_API_KEY"];

/// How often a project's event task looks whether the project stopped.
const STOP_CHECK: Duration = Duration::from_millis(250);

/// `codex_instances::begin_launch`. The only seam between this module's tests
/// and that one, with [`paths`] and [`subscribe`]: a test's stand-in instance
/// answers first, and an id it does not know goes to the real module.
fn begin_launch(
    instance_id: &str,
    project_id: Uuid,
    pane_id: u32,
) -> Result<(CodexInstancePaths, CodexInstanceTab), String> {
    #[cfg(test)]
    if let Some(answer) = stand_in::begin_launch(instance_id) {
        return answer;
    }
    let (paths, lease) = crate::codex_instances::begin_launch(instance_id, project_id, pane_id)?;
    let sign_in = lease.sign_in().to_string();
    let tab = CodexInstanceTab::new(instance_id, &sign_in, Box::new(lease));
    Ok((paths, tab))
}

fn paths(instance_id: &str) -> Option<CodexInstancePaths> {
    #[cfg(test)]
    if let Some(paths) = stand_in::paths(instance_id) {
        return Some(paths);
    }
    crate::codex_instances::paths(instance_id)
}

/// Subscribe before the first launch of a project: an event sent earlier is
/// not seen.
pub(super) fn subscribe() -> broadcast::Receiver<InstanceEvent> {
    #[cfg(test)]
    return stand_in::subscribe();
    #[cfg(not(test))]
    crate::codex_instances::subscribe()
}

/// Why this tab may not run on its instance now: the status it shows. The same
/// question a launch asks, so that both always agree, also while a sign-out is
/// under way.
fn refusal(instance_id: &str, project_id: Uuid, pane_id: u32) -> Option<String> {
    begin_launch(instance_id, project_id, pane_id).err()
}

/// Whether a saved tab may run here, for the pane hosts a starting project
/// keeps.
pub(super) fn may_run(pane: &shared::PaneConfig, project_id: Uuid) -> bool {
    match instance_of(pane) {
        Some(id) => refusal(id, project_id, pane.pane_id).is_none(),
        None => true,
    }
}

/// The instance of a saved tab. An id on another provider's tab means
/// nothing and is dropped at the next save.
pub(super) fn instance_of(pane: &shared::PaneConfig) -> Option<&str> {
    pane.codex_instance
        .as_deref()
        .filter(|_| pane.provider == Provider::Codex)
}

/// Why a tab with an instance cannot exist in this form. The server refuses
/// these too. Ignoring the id would run the tab on the Default login.
pub(super) fn unsupported_tab(
    codex_instance: Option<&str>,
    kind: shared::PaneKind,
    provider: Provider,
    is_task: bool,
) -> Option<&'static str> {
    codex_instance?;
    if provider != Provider::Codex || !kind.is_terminal() {
        return Some("[Tab refused: only a Codex terminal tab can use a Codex instance]");
    }
    is_task.then_some("[Tab refused: a CLI task always uses the Default Codex login]")
}

/// Where a tab of `instance_id` runs, and its count on that instance. The
/// error is a launch error in the usual brackets, around the tab's status.
pub(super) fn begin(
    instance_id: &str,
    project_id: Uuid,
    pane_id: u32,
    terminal_panes: &TerminalPanes,
) -> Result<(CodexInstancePaths, CodexInstanceTab), String> {
    match begin_launch(instance_id, project_id, pane_id) {
        Ok(started) => Ok(started),
        Err(status) => {
            // Nor may a process from before outlive the refusal.
            let previous = terminal_panes
                .lock()
                .ok()
                .and_then(|mut panes| panes.remove(&pane_id));
            if let Some(previous) = previous {
                previous.shutdown();
            }
            if let Err(error) = crate::pane_host::end_pane_hosts(project_id, pane_id) {
                tracing::warn!(pane_id, %error, "could not end the pane host of a refused Codex tab");
            }
            Err(format!("[{status}]"))
        }
    }
}

/// After a launch, once its terminal is in the registry: end it again if the
/// login went meanwhile. A sign-out refuses new launches before it sends its
/// event, so either this sees the refusal or the event finds the terminal.
pub(super) fn confirm(
    instance_id: &str,
    project_id: Uuid,
    pane_id: u32,
    launched: Uuid,
    terminal_panes: &TerminalPanes,
    server_tx: &tokio_mpsc::Sender<CliToServer>,
) -> Result<(), String> {
    let Some(status) = refusal(instance_id, project_id, pane_id) else {
        return Ok(());
    };
    let handle = terminal_panes.lock().ok().and_then(|mut panes| {
        panes
            .get(&pane_id)
            .is_some_and(|handle| handle.instance_id() == launched)
            .then(|| panes.remove(&pane_id))
            .flatten()
    });
    if let Some(handle) = handle {
        handle.shutdown();
    }
    // The terminal may already have announced itself as running, and the
    // caller's report names no terminal. On a thread, because a project that
    // is starting has nobody emptying this queue yet.
    let server_tx = server_tx.clone();
    let frames = crate::launch_status::exited_frames(project_id, pane_id, Some(launched), &status);
    thread::spawn(move || {
        for frame in frames {
            let _ = server_tx.blocking_send(frame);
        }
    });
    Err(format!("[{status}]"))
}

/// The environment of a tab on an instance. `OPENAI_API_KEY` is left alone:
/// Codex does not take its login from it, and a project's tests may need it.
pub(super) fn append_env(paths: &CodexInstancePaths, env: &mut Vec<(String, String)>) {
    for (name, path) in [
        (CODEX_HOME_ENV, &paths.home),
        (CODEX_SQLITE_HOME_ENV, &paths.sqlite),
    ] {
        env.push((name.to_string(), path.to_string_lossy().into_owned()));
    }
    for name in CODEX_LOGIN_OVERRIDES {
        env.push((name.to_string(), String::new()));
    }
}

/// The Codex home that holds a tab's conversations. `None` when its instance
/// is not on this machine; the Default home is then no substitute.
pub(super) fn codex_home(codex_instance: Option<&str>) -> Option<CodexHome> {
    match codex_instance {
        None => CodexHome::default_login(),
        Some(id) => paths(id).map(|paths| CodexHome::at(paths.home)),
    }
}

/// A Codex tab whose conversation is to be found by its provider's processes.
#[cfg(target_os = "linux")]
pub(super) struct RunningCodexTab {
    pub(super) pane_id: u32,
    pub(super) process_group_id: i32,
    pub(super) cwd: PathBuf,
    pub(super) codex_instance: Option<String>,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) struct LocatedRollouts {
    /// By provider process group.
    pub(super) paths: HashMap<i32, PathBuf>,
    /// The tabs whose home could not be asked this time.
    pub(super) failed: HashMap<u32, anyhow::Error>,
}

/// Find each tab's rollout in its own Codex home, and in no other. A home that
/// is slow or fails affects only its own tabs.
#[cfg(target_os = "linux")]
pub(super) fn locate_rollouts(tabs: &[RunningCodexTab]) -> LocatedRollouts {
    let mut located = LocatedRollouts::default();
    let mut unlocated: HashMap<CodexHome, crate::transcript::codex_daemon::UnlocatedPanes> =
        HashMap::new();
    let mut home_of_tab = HashMap::new();
    for tab in tabs {
        let Some(home) = codex_home(tab.codex_instance.as_deref()) else {
            continue;
        };
        match crate::transcript::find_codex_rollout_for_process_group(
            &home,
            &tab.cwd,
            tab.process_group_id,
        ) {
            Some(path) => {
                located.paths.insert(tab.process_group_id, path);
            }
            None => {
                unlocated
                    .entry(home.clone())
                    .or_default()
                    .insert(tab.process_group_id, tab.cwd.clone());
                home_of_tab.insert(tab.pane_id, home);
            }
        }
    }
    for (home, answer) in crate::transcript::codex_daemon::find_rollouts_by_home(&unlocated) {
        match answer {
            Ok(paths) => located.paths.extend(paths),
            Err(error) => {
                let error = format!("{error:#}");
                located.failed.extend(
                    home_of_tab
                        .iter()
                        .filter(|(_, tab_home)| **tab_home == home)
                        .map(|(pane_id, _)| (*pane_id, anyhow::anyhow!(error.clone()))),
                );
            }
        }
    }
    located
}

/// The tabs of one project that instance events are for.
#[derive(Clone)]
pub(super) struct ProjectTabs {
    pub(super) session_id: Uuid,
    pub(super) pane_metas: PaneMetas,
    pub(super) terminal_panes: TerminalPanes,
}

impl ProjectTabs {
    /// End this project's tabs whenever the login of their instance goes,
    /// until the project stops. The stop itself ends every terminal.
    ///
    /// A task of its own, not part of the tab event loop: a launch can hold
    /// that loop for longer than a sign-out waits.
    pub(super) async fn follow(
        self,
        mut events: broadcast::Receiver<InstanceEvent>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
        shutdown: Arc<AtomicBool>,
    ) {
        // Reports queue here, so that a server that is away delays none of the
        // endings and their order is kept.
        let (reports, mut queued) = tokio_mpsc::unbounded_channel::<CliToServer>();
        tokio::spawn(async move {
            while let Some(frame) = queued.recv().await {
                if server_tx.send(frame).await.is_err() {
                    break;
                }
            }
        });
        while !shutdown.load(Ordering::SeqCst) {
            let ended = match tokio::time::timeout(STOP_CHECK, events.recv()).await {
                Err(_) => continue,
                Ok(Ok(InstanceEvent::Ended {
                    instance_id,
                    status,
                })) => vec![(instance_id, status.to_string())],
                // Some events were missed, and any instance may be among them.
                Ok(Err(broadcast::error::RecvError::Lagged(missed))) => {
                    tracing::warn!(
                        missed,
                        "missed Codex instance events; asking about every tab"
                    );
                    self.refused_instances()
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
            };
            for (instance_id, status) in ended {
                let tabs = self.clone();
                let frames =
                    tokio::task::spawn_blocking(move || tabs.end(&instance_id, &status)).await;
                for frame in frames.into_iter().flatten() {
                    let _ = reports.send(frame);
                }
            }
        }
    }

    /// The instances of this project's tabs that may not run now.
    fn refused_instances(&self) -> Vec<(String, String)> {
        let tabs: HashMap<String, u32> = self
            .pane_metas
            .lock()
            .map(|metas| {
                metas
                    .iter()
                    .filter_map(|(pane_id, meta)| Some((meta.codex_instance.clone()?, *pane_id)))
                    .collect()
            })
            .unwrap_or_default();
        tabs.into_iter()
            .filter_map(|(id, pane_id)| {
                let status = refusal(&id, self.session_id, pane_id)?;
                Some((id, status))
            })
            .collect()
    }

    /// End the terminals on `instance_id`, record `status` for its tabs, and
    /// return the frames that report them. Blocks while the terminals end.
    fn end(&self, instance_id: &str, status: &str) -> Vec<CliToServer> {
        let mut tabs: Vec<u32> = self
            .pane_metas
            .lock()
            .map(|metas| {
                metas
                    .iter()
                    .filter(|(_, meta)| meta.codex_instance.as_deref() == Some(instance_id))
                    .map(|(pane_id, _)| *pane_id)
                    .collect()
            })
            .unwrap_or_default();
        tabs.sort_unstable();
        // By the terminals' own record too: a tab that is being switched to
        // another provider has already dropped the id, not yet its process.
        let mut terminals: HashMap<u32, TerminalRuntimeHandle> = self
            .terminal_panes
            .lock()
            .map(|mut panes| {
                let on_instance: Vec<u32> = panes
                    .iter()
                    .filter(|(_, handle)| handle.codex_instance() == Some(instance_id))
                    .map(|(pane_id, _)| *pane_id)
                    .collect();
                on_instance
                    .into_iter()
                    .filter_map(|pane_id| Some((pane_id, panes.remove(&pane_id)?)))
                    .collect()
            })
            .unwrap_or_default();
        tracing::info!(
            session_id = %self.session_id,
            instance = instance_id,
            ?tabs,
            running = terminals.len(),
            "a Codex instance's login is going; ending its tabs"
        );
        // Together: a pane host takes a moment to end, and the sign-out waits
        // for all of them.
        thread::scope(|scope| {
            for handle in terminals.values() {
                scope.spawn(|| handle.shutdown());
            }
        });

        let mut frames = Vec::new();
        for pane_id in tabs {
            let failed = crate::launch_status::LaunchStatus::Failed(status.to_string());
            let terminal = terminals
                .remove(&pane_id)
                .map(|handle| handle.instance_id());
            if terminal.is_none()
                && crate::launch_status::get(self.session_id, pane_id).as_ref() == Some(&failed)
            {
                continue;
            }
            crate::launch_status::set(self.session_id, pane_id, failed);
            frames.extend(crate::launch_status::exited_frames(
                self.session_id,
                pane_id,
                terminal,
                status,
            ));
            frames.push(CliToServer::Output {
                session_id: self.session_id,
                data: format!("[{status}]"),
                output_type: shared::OutputType::System,
                pane_type: None,
                pane_id: Some(pane_id),
            });
        }
        frames
    }
}

#[cfg(test)]
pub(super) mod stand_in;
#[cfg(test)]
mod tests;
