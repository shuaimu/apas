use super::stand_in::{announce, StandIn, EVENT_CAPACITY};
use super::*;
use crate::codex_instances::{MISSING_STATUS, SIGNED_OUT_STATUS};
use crate::launch_status::LaunchStatus;
use shared::{PaneKind, TerminalLifecycle};
use std::time::Instant;

// --- what every test here needs -------------------------------------------

/// One environment variable for as long as this is held. The isolated config
/// holds the lock that serialises such changes.
struct EnvVar(&'static str, Option<std::ffi::OsString>);

impl EnvVar {
    fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let before = Self(name, std::env::var_os(name));
        std::env::set_var(name, value);
        before
    }

    fn unset(name: &'static str) -> Self {
        let before = Self(name, std::env::var_os(name));
        std::env::remove_var(name);
        before
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        match self.1.take() {
            Some(value) => std::env::set_var(self.0, value),
            None => std::env::remove_var(self.0),
        }
    }
}

/// A machine of its own: home, config, runtime files and temporary directory.
fn on_a_test_machine<T>(test: impl FnOnce(&Path) -> T) -> T {
    crate::project::test_support::with_isolated_config(|| {
        let root = tempfile::tempdir().unwrap();
        let runtime = root.path().join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        let _runtime = EnvVar::set("XDG_RUNTIME_DIR", &runtime);
        let _codex_home = EnvVar::unset("CODEX_HOME");
        test(root.path())
    })
}

fn within(limit: Duration, done: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while !done() {
        if started.elapsed() > limit {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
    true
}

const SOON: Duration = Duration::from_secs(20);

/// Codex, as far as a launch can tell: it writes down how it was started, and
/// runs until its terminal closes or a line arrives.
struct StandInCodex {
    path: PathBuf,
    launches: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Launch {
    home: String,
    sqlite: String,
    access_token: String,
    api_key: String,
    openai_key: String,
    args: String,
    pid: u32,
}

impl StandInCodex {
    fn new(root: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let launches = root.join("launches");
        std::fs::create_dir_all(&launches).unwrap();
        let path = root.join("codex");
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n\
                 cd '{}'\n\
                 for value in \"${{CODEX_HOME-unset}}\" \"${{CODEX_SQLITE_HOME-unset}}\" \
                 \"${{CODEX_ACCESS_TOKEN-unset}}\" \"${{CODEX_API_KEY-unset}}\" \
                 \"${{OPENAI_API_KEY-unset}}\" \"$*\" \"$$\"; do echo \"$value\"; done > $$.part\n\
                 n=0; while ! ln $$.part $n 2>/dev/null; do n=$((n+1)); done\n\
                 read line\n",
                launches.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        Self { path, launches }
    }

    fn path(&self) -> &str {
        self.path.to_str().unwrap()
    }

    fn launch(&self, index: usize) -> Option<Launch> {
        let written = std::fs::read_to_string(self.launches.join(index.to_string())).ok()?;
        let mut lines = written.lines().map(ToString::to_string);
        let mut next = || lines.next().unwrap();
        Some(Launch {
            home: next(),
            sqlite: next(),
            access_token: next(),
            api_key: next(),
            openai_key: next(),
            args: next(),
            pid: next().parse().unwrap(),
        })
    }

    fn wait_for(&self, index: usize) -> Launch {
        assert!(
            within(SOON, || self.launch(index).is_some()),
            "launch {index} never came"
        );
        self.launch(index).unwrap()
    }

    /// How often it was started so far, a moment from now.
    fn launches(&self) -> usize {
        thread::sleep(Duration::from_millis(300));
        (0..).take_while(|n| self.launch(*n).is_some()).count()
    }
}

/// A conversation of a person in `codex_home`, as Codex records it.
fn record_session(codex_home: &Path, cwd: &Path) -> (Uuid, PathBuf) {
    let id = Uuid::new_v4();
    let day = codex_home.join("sessions/2026/12/28");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-{id}.jsonl"));
    std::fs::write(
        &path,
        serde_json::json!({
            "timestamp": "2026-12-28T00:00:00Z",
            "type": "session_meta",
            "payload": {"id": id, "cwd": cwd, "source": "cli"}
        })
        .to_string(),
    )
    .unwrap();
    (id, path)
}

fn default_home() -> PathBuf {
    dirs::home_dir().unwrap().join(".codex")
}

fn codex_pane(
    pane_id: u32,
    machine: Option<(Uuid, &str)>,
    codex_instance: Option<&str>,
) -> shared::PaneConfig {
    shared::PaneConfig {
        cli_task: None,
        pane_id,
        provider: Provider::Codex,
        mode: shared::PaneMode::Interactive,
        kind: PaneKind::Terminal,
        session_id: Uuid::new_v4(),
        is_paused: false,
        stop_requested: false,
        prompt: None,
        min_iteration_interval_minutes: None,
        label: Some(format!("Codex {pane_id}")),
        model: None,
        effort: None,
        worktree_path: None,
        role: None,
        goal: None,
        backstory: None,
        plan_review_mode: shared::PlanReviewMode::default(),
        manual_mode: false,
        managed: false,
        machine_id: machine.map(|(machine_id, _)| machine_id),
        hostname: machine.map(|(_, host)| host.to_string()),
        codex_instance: codex_instance.map(ToString::to_string),
    }
}

fn codex_meta(codex_instance: Option<&str>) -> PaneMeta {
    PaneMeta {
        cli_task: None,
        kind: PaneKind::Terminal,
        mode: shared::PaneMode::Interactive,
        provider: Provider::Codex,
        label: "Codex 1".to_string(),
        prompt: None,
        model: None,
        effort: None,
        min_iteration_interval_minutes: None,
        child_process: Arc::new(Mutex::new(None)),
        streaming_interrupt_tx: Arc::new(Mutex::new(None)),
        control_response_tx: Arc::new(Mutex::new(None)),
        pending_questions: Arc::new(Mutex::new(HashMap::new())),
        effort_arc: Arc::new(Mutex::new(None)),
        worktree_path: None,
        role: None,
        goal: None,
        backstory: None,
        plan_review_mode: shared::PlanReviewMode::default(),
        plan_review_mode_arc: Arc::new(Mutex::new(shared::PlanReviewMode::default())),
        pending_plan_reviews: Arc::new(Mutex::new(HashMap::new())),
        manual_mode: false,
        managed: false,
        codex_instance: codex_instance.map(ToString::to_string),
    }
}

fn write_project(dir: &Path, panes: Vec<shared::PaneConfig>) -> ProjectMetadata {
    let mut metadata = ProjectMetadata::with_id_and_name(Uuid::new_v4(), Some("demo".to_string()));
    metadata.panes = panes;
    std::fs::write(
        crate::project::get_apas_path(dir),
        serde_json::to_string_pretty(&metadata).unwrap(),
    )
    .unwrap();
    metadata
}

fn instances_on_disk(dir: &Path) -> HashMap<u32, Option<String>> {
    crate::project_instances::read_project_metadata(dir)
        .unwrap()
        .panes
        .into_iter()
        .map(|pane| (pane.pane_id, pane.codex_instance))
        .collect()
}

fn owner(machine_id: Uuid) -> PaneOwner {
    PaneOwner::Instance {
        machine_id,
        hostname: Some("zoo-005".to_string()),
    }
}

struct Terminals {
    session_id: Uuid,
    panes: TerminalPanes,
    server_tx: tokio_mpsc::Sender<CliToServer>,
    frames: tokio_mpsc::Receiver<CliToServer>,
    cwd: PathBuf,
}

impl Terminals {
    fn new(cwd: &Path) -> Self {
        let (server_tx, frames) = tokio_mpsc::channel(256);
        Self {
            session_id: Uuid::new_v4(),
            panes: Default::default(),
            server_tx,
            frames,
            cwd: cwd.to_path_buf(),
        }
    }

    /// The one function through which every terminal starts.
    fn start(
        &self,
        pane_id: u32,
        codex: &StandInCodex,
        codex_instance: Option<&str>,
        resume: Option<Uuid>,
    ) -> Result<(), String> {
        spawn_terminal_pane(
            &self.panes,
            pane_id,
            self.session_id,
            resume.unwrap_or_else(Uuid::new_v4),
            &Provider::Codex,
            None,
            codex_instance,
            codex.path(),
            self.cwd.to_str().unwrap(),
            None,
            &self.server_tx,
            resume.is_some(),
            None,
        )
    }

    fn running(&self) -> Vec<u32> {
        let mut running: Vec<u32> = self.panes.lock().unwrap().keys().copied().collect();
        running.sort_unstable();
        running
    }
}

impl Drop for Terminals {
    fn drop(&mut self) {
        if let Ok(mut panes) = self.panes.lock() {
            for (_, handle) in panes.drain() {
                handle.shutdown();
            }
        }
    }
}

/// The statuses with which tabs were reported as exited, by pane, with the
/// terminal the report names.
fn exits(frames: &[CliToServer]) -> Vec<(u32, Option<Uuid>, String)> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            CliToServer::TerminalState {
                pane_id,
                instance_id,
                lifecycle: TerminalLifecycle::Exited,
                status,
                ..
            } => Some((*pane_id, *instance_id, status.clone().unwrap_or_default())),
            _ => None,
        })
        .collect()
}

// --- starting a tab -------------------------------------------------------

/// Both kinds of tab under a daemon whose own environment holds logins, each
/// with a saved conversation in the other's home too.
#[test]
fn a_tab_starts_with_its_own_login_and_conversations_and_no_others() {
    on_a_test_machine(|root| {
        let _token = EnvVar::set("CODEX_ACCESS_TOKEN", "the daemon's");
        let _key = EnvVar::set("CODEX_API_KEY", "the daemon's");
        let _openai = EnvVar::set("OPENAI_API_KEY", "a project's");
        let codex = StandInCodex::new(root);
        let instance = StandIn::new(root);
        let (on_default, _) = record_session(&default_home(), root);
        let (on_instance, _) = record_session(&instance.paths.home, root);
        let terminals = Terminals::new(root);
        let sqlite = std::env::temp_dir()
            .join(format!("apas-codex-sqlite-{}", unsafe { libc::getuid() }))
            .display()
            .to_string();
        let resumes = |id: Uuid| format!("resume {id} --dangerously-bypass-approvals-and-sandbox");
        let picker = "resume --dangerously-bypass-approvals-and-sandbox";

        for (index, (codex_instance, conversation, args)) in [
            // As before instances: nothing is set but the SQLite directory.
            (None, on_default, resumes(on_default)),
            (None, on_instance, picker.to_string()),
            (Some(&instance), on_instance, resumes(on_instance)),
            // Codex's own list, of this home's conversations.
            (Some(&instance), on_default, picker.to_string()),
        ]
        .into_iter()
        .enumerate()
        {
            let id = codex_instance.map(|instance| instance.id.as_str());
            terminals
                .start(index as u32, &codex, id, Some(conversation))
                .unwrap();
            let launch = codex.wait_for(index);
            let expected = match codex_instance {
                None => Launch {
                    home: "unset".to_string(),
                    sqlite: sqlite.clone(),
                    access_token: "the daemon's".to_string(),
                    api_key: "the daemon's".to_string(),
                    openai_key: "a project's".to_string(),
                    args,
                    pid: launch.pid,
                },
                Some(instance) => Launch {
                    home: instance.paths.home.display().to_string(),
                    sqlite: instance.paths.sqlite.display().to_string(),
                    access_token: String::new(),
                    api_key: String::new(),
                    openai_key: "a project's".to_string(),
                    args,
                    pid: launch.pid,
                },
            };
            assert_eq!(launch, expected, "launch {index}");
        }
        assert_eq!(instance.leases(), 2, "each tab counts, Default ones do not");
        assert_eq!(
            CodexHome::default_login(),
            Some(CodexHome::at(default_home()))
        );
        let names = |codex_instance| {
            build_pane_env_overrides(&Provider::Codex, None, codex_instance)
                .unwrap()
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(None), ["CODEX_SQLITE_HOME"]);
        assert_eq!(
            names(Some(&instance.paths)),
            [
                "CODEX_HOME",
                "CODEX_SQLITE_HOME",
                "CODEX_ACCESS_TOKEN",
                "CODEX_API_KEY"
            ]
        );
    });
}

/// Signed out, deleted, or an instance of another machine, which this one has
/// never heard of. In each case what ran for the tab before ends as well.
#[test]
fn a_tab_whose_instance_cannot_be_used_starts_nowhere() {
    on_a_test_machine(|root| {
        let codex = StandInCodex::new(root);
        let mut terminals = Terminals::new(root);
        let (signed_out, deleted) = (StandIn::new(root), StandIn::new(root));
        signed_out.refuse(SIGNED_OUT_STATUS);
        deleted.refuse(MISSING_STATUS);
        let elsewhere = "0123456789ab";
        for (id, status) in [
            (signed_out.id.as_str(), SIGNED_OUT_STATUS),
            (deleted.id.as_str(), MISSING_STATUS),
            (elsewhere, MISSING_STATUS),
        ] {
            let before = codex.launches();
            terminals.start(1, &codex, None, None).unwrap();
            let previous = codex.wait_for(before).pid;
            let ran_before = terminals.panes.lock().unwrap()[&1].instance_id();
            let host = pane_host_on(terminals.session_id, 1, Some(id));

            let error = terminals
                .start(1, &codex, Some(id), Some(Uuid::new_v4()))
                .unwrap_err();

            assert_eq!(crate::launch_status::status_text(&error), status);
            assert!(terminals.running().is_empty());
            assert!(
                within(SOON, || !crate::process_info::alive(previous)),
                "what ran before is ended"
            );
            assert!(!host.exists(), "and so is its pane host");
            assert_eq!(codex.launches(), before + 1, "nothing else was started");
            // Nor started and ended at once, too soon to write anything down:
            // every terminal announces itself.
            let mut reported = HashSet::new();
            while let Ok(frame) = terminals.frames.try_recv() {
                match frame {
                    CliToServer::TerminalState { instance_id, .. }
                    | CliToServer::TerminalOutput { instance_id, .. }
                    | CliToServer::TerminalExited { instance_id, .. } => {
                        reported.insert(instance_id);
                    }
                    _ => {}
                }
            }
            assert_eq!(reported, HashSet::from([Some(ran_before)]));
        }
        assert_eq!(signed_out.leases() + deleted.leases(), 0);
    });
}

/// The files of a pane host whose tmux session does not exist, so that ending
/// it signals nothing.
fn pane_host_on(project_id: Uuid, pane_id: u32, codex_instance: Option<&str>) -> PathBuf {
    let runtime_id = Uuid::new_v4();
    let login = codex_instance.map(|instance| crate::pane_host::CodexLogin {
        instance,
        sign_in: "one sign-in",
    });
    let paths = crate::pane_host::runtime_paths(project_id, pane_id, runtime_id).unwrap();
    let descriptor = crate::pane_host::RuntimeDescriptor {
        protocol_version: crate::pane_host::HOST_PROTOCOL_VERSION,
        project_id,
        pane_id,
        runtime_id,
        instance_id: Uuid::new_v4(),
        owner_uid: unsafe { libc::getuid() },
        controller_generation: 1,
        controller_id: None,
        session_name: crate::pane_host::host_session_name(pane_id, runtime_id, login),
        socket_path: paths.socket.clone(),
        credential_path: paths.credential.clone(),
        created_at_unix_ms: 0,
        codex_instance: None,
    };
    crate::pane_host::write_private(
        &paths.descriptor,
        serde_json::to_string(&descriptor).unwrap().as_bytes(),
    )
    .unwrap();
    paths.dir
}

/// The login goes while the tab is starting: after it was let in, and before
/// its terminal is where the event would find it.
#[test]
fn a_sign_out_during_a_launch_ends_that_tab_too() {
    on_a_test_machine(|root| {
        let codex = StandInCodex::new(root);
        let instance = StandIn::new(root);
        let mut terminals = Terminals::new(root);
        instance.refuse_after_next_launch(SIGNED_OUT_STATUS);

        let error = terminals
            .start(1, &codex, Some(&instance.id), None)
            .unwrap_err();

        assert_eq!(crate::launch_status::status_text(&error), SIGNED_OUT_STATUS);
        assert!(terminals.running().is_empty());
        assert!(
            instance.wait_until_free(SOON),
            "the sign-out can go on: nothing of the tab runs"
        );
        // It may have announced itself as running, so the report names it.
        let mut frames = Vec::new();
        let started = Instant::now();
        while exits(&frames).is_empty() && started.elapsed() < SOON {
            match terminals.frames.try_recv() {
                Ok(frame) => frames.push(frame),
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
        let running = frames.iter().find_map(|frame| match frame {
            CliToServer::TerminalState {
                instance_id,
                lifecycle: TerminalLifecycle::Running,
                ..
            } => *instance_id,
            _ => None,
        });
        assert!(running.is_some());
        assert_eq!(
            exits(&frames),
            [(1, running, SIGNED_OUT_STATUS.to_string())]
        );
    });
}

#[test]
fn only_a_codex_terminal_tab_that_is_no_task_can_have_an_instance() {
    let refusal = |id, kind, provider, task| unsupported_tab(id, kind, provider, task).is_some();
    let id = Some("0123456789ab");
    assert!(!refusal(id, PaneKind::Terminal, Provider::Codex, false));
    assert!(refusal(id, PaneKind::Agent, Provider::Codex, false));
    assert!(refusal(id, PaneKind::Terminal, Provider::Claude, false));
    assert!(refusal(id, PaneKind::Terminal, Provider::Codex, true));
    // And the Default login is as free as before.
    for kind in [PaneKind::Agent, PaneKind::Terminal] {
        for provider in [Provider::Claude, Provider::Codex, Provider::Omp] {
            assert!(!refusal(None, kind, provider, false));
            assert!(!refusal(None, kind, provider, true));
        }
    }
}

// --- a login that goes ----------------------------------------------------

/// Runs `ProjectTabs::follow` for the tabs of one project.
struct Followed {
    runtime: tokio::runtime::Runtime,
    shutdown: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Followed {
    fn start(
        terminals: &Terminals,
        tabs: &[(u32, Option<&str>)],
        events: broadcast::Receiver<InstanceEvent>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
    ) -> Self {
        let tabs = ProjectTabs {
            session_id: terminals.session_id,
            pane_metas: Arc::new(Mutex::new(
                tabs.iter()
                    .map(|(pane_id, instance)| (*pane_id, codex_meta(*instance)))
                    .collect(),
            )),
            terminal_panes: terminals.panes.clone(),
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let task = runtime.spawn(tabs.follow(events, server_tx, shutdown.clone()));
        Self {
            runtime,
            shutdown,
            task,
        }
    }

    /// Everything reported until nothing more comes for a while.
    fn reported(
        &self,
        frames: &mut tokio_mpsc::Receiver<CliToServer>,
        first: Duration,
    ) -> Vec<CliToServer> {
        self.runtime.block_on(async {
            let mut seen = Vec::new();
            let mut wait = first;
            while let Ok(Some(frame)) = tokio::time::timeout(wait, frames.recv()).await {
                seen.push(frame);
                wait = Duration::from_millis(500);
            }
            seen
        })
    }

    fn stop(self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.runtime
            .block_on(async { tokio::time::timeout(SOON, self.task).await })
            .expect("it follows the project's end")
            .unwrap();
    }
}

#[test]
fn a_sign_out_ends_and_reports_exactly_the_tabs_on_that_instance() {
    on_a_test_machine(|root| {
        let codex = StandInCodex::new(root);
        let (gone, other) = (StandIn::new(root), StandIn::new(root));
        let terminals = Terminals::new(root);
        let tabs = [
            (1, Some(gone.id.as_str())),
            (2, Some(gone.id.as_str())),
            (3, Some(other.id.as_str())),
            (4, None),
            // Never started, as after a failed launch.
            (5, Some(gone.id.as_str())),
        ];
        for (index, (pane_id, instance)) in tabs.iter().take(4).enumerate() {
            terminals.start(*pane_id, &codex, *instance, None).unwrap();
            codex.wait_for(index);
        }
        let terminal_of = |pane_id: u32| terminals.panes.lock().unwrap()[&pane_id].instance_id();
        let (first, second) = (terminal_of(1), terminal_of(2));
        // A server that is away: nobody takes the reports yet, and the queue
        // holds one.
        let (server_tx, mut frames) = tokio_mpsc::channel(1);
        let followed = Followed::start(&terminals, &tabs, subscribe(), server_tx);

        gone.end(SIGNED_OUT_STATUS);

        assert!(
            gone.wait_until_free(Duration::from_secs(12)),
            "within the time a sign-out waits, also without a server"
        );
        assert!(within(SOON, || terminals.running() == [3, 4]));
        assert_eq!((gone.leases(), other.leases()), (0, 1));
        let reported = followed.reported(&mut frames, SOON);
        let status = SIGNED_OUT_STATUS.to_string();
        assert_eq!(
            exits(&reported),
            [
                (1, Some(first), status.clone()),
                (2, Some(second), status.clone()),
                (5, None, status.clone()),
            ]
        );
        // The older exit frame and the line in the conversation, for each.
        for pane_id in [1, 2, 5] {
            assert!(reported.iter().any(|frame| matches!(
                frame,
                CliToServer::TerminalExited { pane_id: pane, status: Some(text), .. }
                    if *pane == pane_id && *text == status
            )));
            assert!(reported.iter().any(|frame| matches!(
                frame,
                CliToServer::Output { pane_id: Some(pane), data, .. }
                    if *pane == pane_id && *data == format!("[{status}]")
            )));
            assert_eq!(
                crate::launch_status::get(terminals.session_id, pane_id),
                Some(LaunchStatus::Failed(status.clone())),
                "for the next registration with the server"
            );
        }
        for pane_id in [3, 4] {
            assert_eq!(
                crate::launch_status::get(terminals.session_id, pane_id),
                None
            );
        }

        // The event repeats while a sign-out waits. A tab says it once.
        gone.end(SIGNED_OUT_STATUS);
        let again = followed.reported(&mut frames, Duration::from_millis(1500));
        assert!(again.is_empty(), "{again:?}");
        // Deleted afterwards: another reason, and no terminal to name.
        gone.end(MISSING_STATUS);
        let deleted = followed.reported(&mut frames, SOON);
        assert_eq!(
            exits(&deleted),
            [1, 2, 5].map(|pane_id| (pane_id, None, MISSING_STATUS.to_string()))
        );
        followed.stop();
        assert_eq!(terminals.running(), [3, 4]);
    });
}

/// A project that was busy for long enough to miss events asks about every
/// instance it has tabs on.
#[test]
fn missed_events_do_not_leave_a_tab_running_on_a_login_that_is_gone() {
    on_a_test_machine(|root| {
        let codex = StandInCodex::new(root);
        let (gone, other) = (StandIn::new(root), StandIn::new(root));
        let terminals = Terminals::new(root);
        let tabs = [
            (1, Some(gone.id.as_str())),
            (2, Some(other.id.as_str())),
            (3, None),
        ];
        for (index, (pane_id, instance)) in tabs.iter().enumerate() {
            terminals.start(*pane_id, &codex, *instance, None).unwrap();
            codex.wait_for(index);
        }
        let events = subscribe();
        gone.end(SIGNED_OUT_STATUS);
        for _ in 0..EVENT_CAPACITY * 2 {
            announce("ffffffffffff", SIGNED_OUT_STATUS);
        }
        let (server_tx, mut frames) = tokio_mpsc::channel(64);
        let followed = Followed::start(&terminals, &tabs, events, server_tx);

        assert!(gone.wait_until_free(SOON));
        let reported = followed.reported(&mut frames, SOON);
        assert_eq!(exits(&reported).len(), 1);
        assert_eq!(terminals.running(), [2, 3]);
        followed.stop();
    });
}

// --- finding a tab's conversation -----------------------------------------

/// A process that has a conversation open, as Codex has the one it writes, in
/// a process group of its own.
#[cfg(target_os = "linux")]
struct Writer(std::process::Child);

#[cfg(target_os = "linux")]
impl Writer {
    fn of(rollout: &Path) -> Self {
        use std::os::unix::process::CommandExt;
        Self(
            Command::new("sleep")
                .arg("60")
                .stdin(std::fs::File::open(rollout).unwrap())
                .process_group(0)
                .spawn()
                .unwrap(),
        )
    }

    fn group(&self) -> i32 {
        self.0.id() as i32
    }
}

#[cfg(target_os = "linux")]
impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_tabs_conversation_is_looked_for_in_its_own_home_only() {
    on_a_test_machine(|root| {
        // /proc names files by their real path.
        let root = &root.canonicalize().unwrap();
        let _home = EnvVar::set("HOME", dirs::home_dir().unwrap().canonicalize().unwrap());
        let (one, two) = (StandIn::new(root), StandIn::new(root));
        // All in one directory, so the directory tells them apart no more.
        let (_, on_default) = record_session(&default_home(), root);
        let (_, on_one) = record_session(&one.paths.home, root);
        let (_, on_two) = record_session(&two.paths.home, root);
        let writers = [&on_default, &on_one, &on_two].map(|rollout| Writer::of(rollout));
        let tab = |pane_id: u32, writer: &Writer, codex_instance: Option<&str>| RunningCodexTab {
            pane_id,
            process_group_id: writer.group(),
            cwd: root.clone(),
            codex_instance: codex_instance.map(ToString::to_string),
        };

        let located = locate_rollouts(&[
            tab(1, &writers[0], None),
            tab(2, &writers[1], Some(&one.id)),
            tab(3, &writers[2], Some(&two.id)),
        ]);
        assert_eq!(
            located.paths,
            HashMap::from([
                (writers[0].group(), on_default.clone()),
                (writers[1].group(), on_one.clone()),
                (writers[2].group(), on_two.clone()),
            ])
        );
        assert!(located.failed.is_empty());

        // A conversation of another home is never taken, not even when the
        // tab's own process has it open, nor for an instance that is not here.
        let located = locate_rollouts(&[
            tab(1, &writers[1], None),
            tab(2, &writers[0], Some(&one.id)),
            tab(3, &writers[1], Some(&two.id)),
        ]);
        assert!(located.paths.is_empty(), "{:?}", located.paths);
        let located = locate_rollouts(&[tab(1, &writers[0], Some("0123456789ab"))]);
        assert!(located.paths.is_empty());
        assert_eq!(codex_home(Some("0123456789ab")), None);

        // One home that cannot be asked costs only its own tabs.
        let socket = one.paths.home.join("app-server-control");
        std::fs::create_dir_all(&socket).unwrap();
        std::fs::write(socket.join("app-server-control.sock"), "").unwrap();
        let tui = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut unlocated = tab(2, &writers[1], Some(&one.id));
        // This process has the listener, and no conversation open.
        unlocated.process_group_id = unsafe { libc::getpgrp() };
        let located = locate_rollouts(&[
            tab(1, &writers[0], None),
            unlocated,
            tab(3, &writers[2], Some(&two.id)),
        ]);
        drop(tui);
        assert_eq!(located.paths.len(), 2);
        assert_eq!(located.failed.keys().copied().collect::<Vec<_>>(), [2]);
    });
}

// --- the roster, `.apas` and usage ----------------------------------------

#[test]
fn a_starting_project_keeps_no_pane_host_of_a_tab_whose_instance_is_unusable() {
    on_a_test_machine(|root| {
        let zoo5 = Uuid::new_v4();
        let here = Some((zoo5, "zoo-005"));
        let (usable, signed_out) = (StandIn::new(root), StandIn::new(root));
        signed_out.refuse(SIGNED_OUT_STATUS);
        let mut leftover = codex_pane(5, here, Some(&usable.id));
        leftover.provider = Provider::Claude;
        let project = write_project(
            root,
            vec![
                codex_pane(1, here, None),
                codex_pane(2, here, Some(&usable.id)),
                codex_pane(3, here, Some(&signed_out.id)),
                codex_pane(4, here, Some("0123456789ab")),
                leftover,
            ],
        )
        .id;

        let start = open_runtime(root, &owner(zoo5)).unwrap();

        let restored: HashMap<u32, Option<String>> = start
            .tabs
            .iter()
            .map(|tab| (tab.0, tab.19.clone()))
            .collect();
        assert_eq!(
            restored,
            HashMap::from([
                (1, None),
                (2, Some(usable.id.clone())),
                (3, Some(signed_out.id.clone())),
                (4, Some("0123456789ab".to_string())),
                // Only a Codex tab can have one.
                (5, None),
            ]),
            "every tab stays, on its own instance"
        );
        assert_eq!(start.terminal_panes, HashSet::from([1, 2, 5]));
        assert_eq!(usable.leases(), 0, "asking does not count a tab in");

        let hosts: Vec<PathBuf> = (1..=4)
            .map(|pane_id| pane_host_on(project, pane_id, None))
            .collect();
        crate::pane_host::reconcile_project_hosts(project, &start.terminal_panes).unwrap();
        assert_eq!(
            hosts.iter().map(|dir| dir.exists()).collect::<Vec<_>>(),
            [true, true, false, false]
        );
    });
}

/// Two machines on one shared home: each saves only its own tabs, and a save
/// used to drop the field from both.
#[test]
fn saving_keeps_the_instance_of_this_machines_tabs_and_of_every_others() {
    on_a_test_machine(|root| {
        let (zoo5, zoo6) = (Uuid::new_v4(), Uuid::new_v4());
        let (ours, theirs) = ("0123456789ab", "ba9876543210");
        let metadata = write_project(
            root,
            vec![
                codex_pane(1, Some((zoo5, "zoo-005")), Some(ours)),
                codex_pane(2, Some((zoo5, "zoo-005")), None),
                codex_pane(3, Some((zoo6, "zoo-006")), Some(theirs)),
            ],
        );
        let sessions: HashMap<u32, Uuid> = metadata.panes[..2]
            .iter()
            .map(|pane| (pane.pane_id, pane.session_id))
            .collect();
        let sessions = Arc::new(Mutex::new(sessions));
        let store = ProjectStore::new(root, owner(zoo5), metadata.clone());
        let metas: PaneMetas = Arc::new(Mutex::new(HashMap::from([
            (1, codex_meta(Some(ours))),
            (2, codex_meta(None)),
        ])));
        let save = || {
            save_pane_configs(
                &store,
                &sessions,
                &metas,
                &Default::default(),
                &Default::default(),
            )
        };

        save();
        let kept = HashMap::from([
            (1, Some(ours.to_string())),
            (2, None),
            (3, Some(theirs.to_string())),
        ]);
        assert_eq!(instances_on_disk(root), kept);
        // The roster the server gets.
        let roster: HashMap<u32, Option<String>> = build_pane_list(
            &store.owner,
            &metas,
            &Default::default(),
            metadata.id,
            &sessions,
            &Default::default(),
            &Default::default(),
        )
        .into_iter()
        .map(|pane| (pane.pane_id, pane.codex_instance))
        .collect();
        assert_eq!(
            roster,
            HashMap::from([(1, Some(ours.to_string())), (2, None)])
        );

        // Closing our tab leaves theirs as it is.
        metas.lock().unwrap().remove(&1);
        sessions.lock().unwrap().remove(&1);
        save();
        assert_eq!(
            instances_on_disk(root),
            HashMap::from([(2, None), (3, Some(theirs.to_string()))])
        );
    });
}

#[test]
fn leaving_codex_leaves_the_instance_for_good() {
    let id = "0123456789ab";
    let mut meta = codex_meta(Some(id));
    // A model, or the same agent again: still this instance's tab.
    meta.switch_agent(None, Some("gpt-5-codex".to_string()));
    assert_eq!(meta.codex_instance.as_deref(), Some(id));
    assert_eq!(meta.model.as_deref(), Some("gpt-5-codex"));
    meta.switch_agent(Some(Provider::Codex), None);
    assert_eq!(meta.codex_instance.as_deref(), Some(id));

    meta.switch_agent(Some(Provider::Claude), None);
    assert_eq!(
        (meta.provider, meta.codex_instance.clone()),
        (Provider::Claude, None)
    );
    meta.switch_agent(Some(Provider::Codex), None);
    assert_eq!(meta.codex_instance, None, "back on the Default login");
}

/// The report this decides on is of the Default login's limits.
#[test]
fn a_tab_on_an_instance_asks_for_no_usage_of_the_default_login() {
    let codex_usage = |instances: &[Option<&str>]| {
        let metas: PaneMetas = Arc::new(Mutex::new(
            instances
                .iter()
                .enumerate()
                .map(|(index, instance)| (index as u32, codex_meta(*instance)))
                .collect(),
        ));
        active_usage_providers(&metas)
    };
    let id = Some("0123456789ab");
    assert_eq!(codex_usage(&[id, id]), (false, false, false));
    assert_eq!(codex_usage(&[None]), (false, true, false));
    assert_eq!(codex_usage(&[id, None]), (false, true, false));
}

/// Without the instance capability a runtime owns every machine's tabs, and
/// its server would route any of them to it.
#[test]
fn only_an_instance_of_a_project_offers_tabs_on_codex_instances() {
    let daemon = crate::config::DaemonConfig::default();
    let offers = |instances| {
        let instance = InstanceIdentity::new(Uuid::new_v4(), &daemon).with_instances(instances);
        cli_capabilities(&instance, true, true)
            .contains(&shared::CODEX_INSTANCES_CAPABILITY.to_string())
    };
    assert!(offers(true));
    assert!(!offers(false));
}

// --- through a server connection ------------------------------------------

/// An APAS server as far as one project's CLI can tell. Every frame it gets
/// is kept.
struct Server {
    runtime: tokio::runtime::Runtime,
    url: String,
    to_cli: tokio_mpsc::UnboundedSender<shared::ServerToCli>,
    frames: Arc<Mutex<Vec<CliToServer>>>,
}

impl Server {
    fn start() -> Self {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let listener = runtime
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (to_cli, mut outgoing) = tokio_mpsc::unbounded_channel::<shared::ServerToCli>();
        let frames = Arc::new(Mutex::new(Vec::new()));
        let received = frames.clone();
        runtime.spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (mut sink, mut source) = tokio_tungstenite::accept_async(stream)
                .await
                .unwrap()
                .split();
            loop {
                let text = tokio::select! {
                    message = source.next() => match message {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(_)) => continue,
                        _ => break,
                    },
                    Some(frame) = outgoing.recv() => {
                        let text = serde_json::to_string(&frame).unwrap();
                        sink.send(Message::Text(text)).await.unwrap();
                        continue;
                    }
                };
                let frame: CliToServer = serde_json::from_str(&text).unwrap();
                let answer = match &frame {
                    CliToServer::Register { capabilities, .. } => {
                        Some(shared::ServerToCli::Registered {
                            cli_id: Uuid::new_v4(),
                            negotiated_capabilities: capabilities.clone(),
                        })
                    }
                    CliToServer::SessionStart { session_id, .. } => {
                        Some(shared::ServerToCli::ProjectPolicy {
                            session_id: *session_id,
                            policy: shared::EffectiveProjectPolicy::default(),
                        })
                    }
                    _ => None,
                };
                received.lock().unwrap().push(frame);
                if let Some(answer) = answer {
                    let text = serde_json::to_string(&answer).unwrap();
                    sink.send(Message::Text(text)).await.unwrap();
                }
            }
        });
        Self {
            runtime,
            url,
            to_cli,
            frames,
        }
    }

    fn send(&self, frame: shared::ServerToCli) {
        self.to_cli.send(frame).unwrap();
    }

    /// The first frame `find` accepts, from the `after`th on.
    fn wait_for<T>(&self, after: usize, find: impl Fn(&CliToServer) -> Option<T>) -> T {
        let found = || {
            self.frames
                .lock()
                .unwrap()
                .iter()
                .skip(after)
                .find_map(&find)
        };
        assert!(
            within(SOON, || found().is_some()),
            "the expected frame never came; since then: {:#?}",
            self.frames
                .lock()
                .unwrap()
                .iter()
                .skip(after)
                .collect::<Vec<_>>()
        );
        found().unwrap()
    }

    fn received(&self) -> usize {
        self.frames.lock().unwrap().len()
    }

    /// The instance of each tab in the first roster from the `after`th frame.
    fn roster(&self, after: usize) -> HashMap<u32, Option<String>> {
        self.wait_for(after, roster_of)
    }

    /// How a tab is reported to have ended: its terminal, if there was one, and
    /// the reason.
    fn exit(&self, after: usize, pane_id: u32) -> (Option<Uuid>, String) {
        self.wait_for(after, |frame| {
            exits(std::slice::from_ref(frame))
                .into_iter()
                .find(|(pane, ..)| *pane == pane_id)
                .map(|(_, terminal, status)| (terminal, status))
        })
    }

    /// The terminals this tab was ever reported with.
    fn terminals_of(&self, after: usize, pane_id: u32) -> HashSet<Uuid> {
        let frames = self.frames.lock().unwrap();
        frames
            .iter()
            .skip(after)
            .filter_map(|frame| match frame {
                CliToServer::TerminalState {
                    pane_id: pane,
                    instance_id: Some(terminal),
                    ..
                } if *pane == pane_id => Some(*terminal),
                _ => None,
            })
            .collect()
    }
}

fn roster_of(frame: &CliToServer) -> Option<HashMap<u32, Option<String>>> {
    match frame {
        CliToServer::PaneList { panes, .. }
        | CliToServer::SessionStart {
            panes: Some(panes), ..
        } => Some(
            panes
                .iter()
                .map(|pane| (pane.pane_id, pane.codex_instance.clone()))
                .collect(),
        ),
        _ => None,
    }
}

/// Every request of a server that starts a tab again says which instance it is
/// on, and nobody but the event loop acts on what is sent here.
#[test]
fn every_request_that_starts_a_tab_names_its_instance() {
    on_a_test_machine(|root| {
        let id = "0123456789ab";
        let machine_id = Uuid::new_v4();
        let metadata = write_project(root, Vec::new());
        let session_id = metadata.id;
        let metas: PaneMetas = Arc::new(Mutex::new(HashMap::from([
            (1, codex_meta(Some(id))),
            (2, codex_meta(None)),
        ])));
        let sessions = Arc::new(Mutex::new(HashMap::from([
            (1, Uuid::new_v4()),
            (2, Uuid::new_v4()),
        ])));
        let server = Server::start();
        let shutdown = Arc::new(AtomicBool::new(false));
        let (_server_tx, output_rx) = tokio_mpsc::channel(8);
        let (status_tx, _status_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let (prompts_tx, prompts_rx) = tokio_mpsc::channel(8);
        let cli = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let connection = {
            let (url, shutdown, metas) = (server.url.clone(), shutdown.clone(), metas.clone());
            let sessions = sessions.clone();
            let working_dir = root.display().to_string();
            let store = ProjectStore::new(root, owner(machine_id), metadata);
            let daemon = crate::config::DaemonConfig::default();
            cli.spawn(async move {
                run_server_connection(
                    &url,
                    "a test token",
                    session_id,
                    &working_dir,
                    output_rx,
                    shutdown,
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    metas,
                    sessions,
                    Default::default(),
                    Default::default(),
                    Default::default(),
                    status_tx,
                    event_tx,
                    Default::default(),
                    InstanceIdentity::new(machine_id, &daemon),
                    store,
                    Default::default(),
                    Arc::new(crate::omp_autopilot::ServerLink::new()),
                    (
                        Arc::new(crate::autopilot_prompts::PromptsReporter::new()),
                        prompts_tx,
                        prompts_rx,
                    ),
                    None,
                )
                .await
            })
        };
        // The next tab that is started, passing over the closing of one.
        let started = || loop {
            match event_rx.recv_timeout(SOON).expect("no tab was started") {
                TuiEvent::AddTabWithConfig {
                    pane_id,
                    kind,
                    provider,
                    codex_instance,
                    ..
                } => break (pane_id, kind, provider, codex_instance),
                TuiEvent::CloseTab { .. } => {}
                other => panic!("unexpected event {other:?}"),
            }
        };
        let codex_terminal = |pane_id: u32, instance: Option<&str>| {
            (
                pane_id,
                PaneKind::Terminal,
                Provider::Codex,
                instance.map(ToString::to_string),
            )
        };
        assert_eq!(
            server.roster(0),
            HashMap::from([(1, Some(id.to_string())), (2, None)])
        );

        // A new tab.
        for (pane_id, instance) in [(50, Some(id)), (51, None)] {
            server.send(shared::ServerToCli::AddPane {
                session_id,
                pane_config: codex_pane(pane_id, None, instance),
                isolated_worktree: false,
                initial_input: None,
            });
            assert_eq!(started(), codex_terminal(pane_id, instance));
        }

        // Input for a tab that lost its worker, which starts it again.
        for (pane_id, instance) in [(1, Some(id)), (2, None)] {
            server.send(shared::ServerToCli::Input {
                session_id,
                data: "hello".to_string(),
                pane_id: Some(pane_id),
            });
            assert_eq!(started(), codex_terminal(pane_id, instance));
        }

        // A reboot, and what is sent again when the tab did not come back. The
        // CLI first looks after 200 ms and is content if it finds the tab, so a
        // slow machine can need another try at taking it away in time.
        for (pane_id, instance) in [(1, Some(id)), (2, None)] {
            let sent_again = (0..20).any(|_| {
                server.send(shared::ServerToCli::RebootPane {
                    session_id,
                    pane_id,
                });
                assert_eq!(started(), codex_terminal(pane_id, instance));
                let meta = metas.lock().unwrap().remove(&pane_id).unwrap();
                let again = event_rx.recv_timeout(Duration::from_secs(8));
                metas.lock().unwrap().insert(pane_id, meta);
                match again {
                    Err(mpsc::RecvTimeoutError::Timeout) => false,
                    Ok(TuiEvent::AddTabWithConfig {
                        pane_id: tab,
                        kind,
                        provider,
                        codex_instance,
                        ..
                    }) => {
                        let sent = (tab, kind, provider, codex_instance);
                        assert_eq!(sent, codex_terminal(pane_id, instance), "sent again");
                        true
                    }
                    other => panic!("unexpected {other:?}"),
                }
            });
            assert!(sent_again);
        }

        // The same agent anew keeps a tab on its instance and in a terminal: a
        // headless Codex would be on the Default login.
        let switch = |pane_id, provider| {
            server.send(shared::ServerToCli::UpdatePaneModel {
                session_id,
                pane_id,
                provider: Some(provider),
                model: None,
            })
        };
        switch(1, Provider::Codex);
        assert_eq!(started(), codex_terminal(1, Some(id)));
        // Another agent leaves the instance, also in `.apas`, and there is no
        // way back to it.
        let after = server.received();
        switch(1, Provider::Claude);
        let (pane_id, _, provider, instance) = started();
        assert_eq!((pane_id, provider, instance), (1, Provider::Claude, None));
        // The roster of the switch before can still be on its way.
        assert!(within(SOON, || {
            let rosters = server.frames.lock().unwrap();
            let last = rosters.iter().skip(after).rev().find_map(roster_of);
            last.is_some_and(|roster| roster.get(&1) == Some(&None))
        }));
        assert_eq!(instances_on_disk(root)[&1], None);
        switch(1, Provider::Codex);
        let (_, _, provider, instance) = started();
        assert_eq!((provider, instance), (Provider::Codex, None));

        shutdown.store(true, Ordering::SeqCst);
        // The connection looks at that only when something happens on it, which
        // without a project around it can take until the next heartbeat.
        server.send(shared::ServerToCli::ProjectPolicy {
            session_id,
            policy: shared::EffectiveProjectPolicy::default(),
        });
        cli.block_on(async { tokio::time::timeout(SOON, connection).await })
            .expect("the connection ends with the project")
            .unwrap()
            .unwrap();
    });
}

/// One whole project: restored, used, signed out, signed in again and stopped.
#[test]
fn a_project_runs_every_tab_on_its_own_login() {
    on_a_test_machine(|root| {
        let codex = StandInCodex::new(root);
        let mut config = crate::config::Config::load().unwrap();
        config.local.codex_path = codex.path().to_string();
        config.local.claude_path = root.join("no-claude").display().to_string();
        config.save().unwrap();

        let (zoo5, zoo6) = (Uuid::new_v4(), Uuid::new_v4());
        let here = Some((zoo5, "zoo-005"));
        let (work, spare) = (StandIn::new(root), StandIn::new(root));
        spare.refuse(SIGNED_OUT_STATUS);
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        let (on_work, _) = record_session(&work.paths.home, &project);
        let (on_default, _) = record_session(&default_home(), &project);
        let mut panes = vec![
            codex_pane(1, here, Some(&work.id)),
            codex_pane(2, here, None),
            codex_pane(3, here, Some(&spare.id)),
            codex_pane(4, Some((zoo6, "zoo-006")), Some("ba9876543210")),
            codex_pane(7, here, Some(&work.id)),
        ];
        panes[4].kind = PaneKind::Agent;
        panes[0].session_id = on_work;
        panes[1].session_id = on_default;
        // Of the tab on `spare`, and there only by mistake: it must not start.
        panes[2].session_id = on_default;
        let session_id = write_project(&project, panes).id;

        let server = Server::start();
        let shutdown = Arc::new(AtomicBool::new(false));
        let cli = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let bypass = "--dangerously-bypass-approvals-and-sandbox";
        let work_home = work.paths.home.display().to_string();

        thread::scope(|scope| {
            let steps = scope.spawn(|| {
                let _stop = StopAtEnd(&shutdown);
                // Restored. The two start in either order of being seen.
                let restored = [codex.wait_for(0), codex.wait_for(1)];
                let of = |home: &str| {
                    restored
                        .iter()
                        .find(|launch| launch.home == home)
                        .unwrap_or_else(|| panic!("no tab in {home}: {restored:?}"))
                };
                assert_eq!(of(&work_home).args, format!("resume {on_work} {bypass}"));
                assert_eq!(of("unset").args, format!("resume {on_default} {bypass}"));
                let default_tab = of("unset").pid;
                assert_eq!(
                    server.roster(0),
                    HashMap::from([
                        (1, Some(work.id.clone())),
                        (2, None),
                        (3, Some(spare.id.clone())),
                        (7, Some(work.id.clone())),
                    ])
                );
                assert!(
                    server.wait_for(0, |frame| match frame {
                        CliToServer::Register { capabilities, .. } => Some(
                            capabilities.contains(&shared::CODEX_INSTANCES_CAPABILITY.to_string())
                        ),
                        _ => None,
                    })
                );
                let signed_out = SIGNED_OUT_STATUS.to_string();
                assert_eq!(server.exit(0, 3), (None, signed_out.clone()));

                // A new tab, and a reboot of the restored one.
                server.send(shared::ServerToCli::AddPane {
                    session_id,
                    pane_config: codex_pane(5, here, Some(&work.id)),
                    isolated_worktree: false,
                    initial_input: None,
                });
                let added = codex.wait_for(2);
                assert_eq!((added.home, added.args), (work_home.clone(), bypass.into()));
                let reboot = |pane_id| {
                    server.send(shared::ServerToCli::RebootPane {
                        session_id,
                        pane_id,
                    })
                };
                reboot(1);
                let rebooted = codex.wait_for(3);
                assert_eq!(rebooted.home, work_home);
                assert_eq!(rebooted.args, format!("resume {on_work} {bypass}"));

                // Signed out: both tabs end, and a reboot does not start one.
                let after = server.received();
                work.end(SIGNED_OUT_STATUS);
                assert!(work.wait_until_free(Duration::from_secs(12)));
                for ended in [1, 5] {
                    let (terminal, status) = server.exit(after, ended);
                    assert!(terminal.is_some());
                    assert_eq!(status, signed_out);
                }
                let after = server.received();
                reboot(1);
                assert_eq!(server.exit(after, 1), (None, signed_out));
                assert_eq!(codex.launches(), 4, "nothing started, on any login");
                assert_eq!(server.terminals_of(after, 1), HashSet::new());
                assert_eq!(server.terminals_of(0, 3), HashSet::new());
                assert!(crate::process_info::alive(default_tab));

                // Signed in again: the same conversation goes on.
                work.sign_in();
                reboot(1);
                let resumed = codex.wait_for(4);
                assert_eq!(resumed.home, work_home);
                assert_eq!(resumed.args, format!("resume {on_work} {bypass}"));

                // What would end up on the Default login is refused: a headless
                // tab, which `.apas` had and input would start, and a task.
                let after = server.received();
                server.send(shared::ServerToCli::Input {
                    session_id,
                    data: "hello".to_string(),
                    pane_id: Some(7),
                });
                let mut task = codex_pane(6, here, Some(&work.id));
                let binding = shared::PaneTaskBinding::new(Uuid::new_v4(), 1, 0, "hello");
                task.cli_task = Some(Box::new(binding));
                server.send(shared::ServerToCli::AddPane {
                    session_id,
                    pane_config: task,
                    isolated_worktree: false,
                    initial_input: Some("hello".to_string()),
                });
                for refused in [6, 7] {
                    server.wait_for(after, |frame| match frame {
                        CliToServer::Output {
                            pane_id: Some(pane_id),
                            data,
                            ..
                        } => (*pane_id == refused && data.starts_with("[Tab refused: "))
                            .then_some(()),
                        _ => None,
                    });
                }
                server.wait_for(after, |frame| {
                    matches!(frame, CliToServer::PaneTaskUpdate { pane_id: 6, .. }).then_some(())
                });
                assert_eq!(codex.launches(), 5);
                assert!(crate::process_info::alive(default_tab), "never touched");
            });
            cli.block_on(run_project(
                &server.url,
                "a test token",
                &project,
                shutdown.clone(),
                zoo5,
                true,
            ))
            .unwrap();
            steps.join().unwrap();
        });

        assert_eq!(
            instances_on_disk(&project),
            HashMap::from([
                (1, Some(work.id.clone())),
                (2, None),
                (3, Some(spare.id.clone())),
                (4, Some("ba9876543210".to_string())),
                (5, Some(work.id.clone())),
                (7, Some(work.id.clone())),
            ])
        );
        assert!(work.wait_until_free(SOON), "a stopped project holds none");
        drop(server.runtime);
    });
}

/// Ends the project also when a step fails, so that the failure is seen.
struct StopAtEnd<'a>(&'a AtomicBool);

impl Drop for StopAtEnd<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The same against the module that keeps the instances, without a stand-in
/// between: a tab starts on the instance's home, a sign-out ends it and waits
/// for it, and nothing starts until someone signs in again.
#[test]
fn a_tab_follows_the_module_that_keeps_the_instances() {
    use crate::codex_instances::testing::TestInstance;
    on_a_test_machine(|root| {
        let codex = StandInCodex::new(root);
        let instance = TestInstance::signed_in();
        let terminals = Terminals::new(root);
        terminals
            .start(1, &codex, Some(&instance.id), None)
            .unwrap();
        terminals.start(2, &codex, None, None).unwrap();
        let homes = [codex.wait_for(0).home, codex.wait_for(1).home];
        assert!(homes.contains(&instance.paths.home.display().to_string()));
        assert!(homes.contains(&"unset".to_string()));
        assert_eq!(instance.running_tabs(), 1);
        assert_eq!(
            codex_home(Some(&instance.id)),
            Some(CodexHome::at(&instance.paths.home))
        );

        let (server_tx, mut frames) = tokio_mpsc::channel(64);
        let tabs = [(1, Some(instance.id.as_str())), (2, None)];
        let events = crate::codex_instances::subscribe();
        let followed = Followed::start(&terminals, &tabs, events, server_tx);
        instance.sign_out();
        assert!(within(Duration::from_secs(12), || {
            instance.running_tabs() == 0
        }));
        assert_eq!(terminals.running(), [2]);
        let ended = exits(&followed.reported(&mut frames, SOON));
        assert_eq!(ended.len(), 1);
        assert_eq!((ended[0].0, ended[0].2.as_str()), (1, SIGNED_OUT_STATUS));
        followed.stop();

        let refused = |status: &str| {
            let error = terminals
                .start(1, &codex, Some(&instance.id), None)
                .unwrap_err();
            assert_eq!(crate::launch_status::status_text(&error), status);
            assert_eq!(terminals.running(), [2]);
        };
        refused(SIGNED_OUT_STATUS);
        instance.sign_in();
        terminals
            .start(1, &codex, Some(&instance.id), None)
            .unwrap();
        assert_eq!(
            codex.wait_for(2).home,
            instance.paths.home.display().to_string()
        );
        instance.delete();
        refused(MISSING_STATUS);
        assert_eq!(codex.launches(), 3);
    });
}

/// A pane host is adopted only by a tab on the sign-in it was started under,
/// so a tab has to carry the one it was let onto.
#[test]
fn a_tab_carries_the_sign_in_it_was_let_onto() {
    use crate::codex_instances::testing::TestInstance;
    let instance = TestInstance::signed_in();
    let (project, panes) = (Uuid::new_v4(), TerminalPanes::default());
    let sign_in_now = || {
        let (_, tab) = begin(&instance.id, project, 1, &panes).unwrap();
        assert_eq!(tab.login().instance, instance.id);
        tab.login().sign_in.to_string()
    };
    let first = sign_in_now();
    assert_eq!(sign_in_now(), first);
    instance.sign_out();
    instance.sign_in();
    assert_ne!(sign_in_now(), first);
}
