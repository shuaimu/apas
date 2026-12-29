//! Decision 2: which tabs may run on a named instance. A tab that may not is
//! refused; it never runs on the machine's own login instead.

use super::*;
use shared::AddPaneStatus;

const READY: &str = "0000000000c0";
const FREE: &str = "0000000000c1";
const UNKNOWN: &str = "0000000000c2";

const CLI: &[&str] = &[
    CODEX,
    "terminal_omp_v1",
    "terminal_opencode_v1",
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
    shared::CLI_LIFECYCLE_CAPABILITY,
];
const OLDER_CLI: &[&str] = &[
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
    shared::CLI_LIFECYCLE_CAPABILITY,
];

/// A project runtime's connection, registered but in no session yet.
pub(super) async fn register_cli(
    w: &World,
    account: Uuid,
    capabilities: &[&str],
) -> (Cli, Vec<String>) {
    let mut cli = Cli::connect(format!("ws://{}/ws/cli", w.address)).await;
    cli.send(&CliToServer::Register {
        token: w.token(account),
        version: Some("26.12.99".to_string()),
        capabilities: owned(capabilities),
    })
    .await;
    match cli
        .next("the registration", |frame| {
            matches!(frame, ServerToCli::Registered { .. })
        })
        .await
    {
        ServerToCli::Registered {
            negotiated_capabilities,
            ..
        } => (cli, negotiated_capabilities),
        _ => unreachable!(),
    }
}

/// The project running on `machine` with `panes`.
pub(super) async fn running(
    w: &World,
    machine: Uuid,
    host: &str,
    capabilities: &[&str],
    panes: Vec<PaneConfig>,
) -> Cli {
    started(w, machine, host, capabilities, panes).await.0
}

/// [`running`], with every frame the runtime was sent while it started.
async fn started(
    w: &World,
    machine: Uuid,
    host: &str,
    capabilities: &[&str],
    panes: Vec<PaneConfig>,
) -> (Cli, Vec<ServerToCli>) {
    let (mut cli, _) = register_cli(w, w.owner, capabilities).await;
    cli.send(&CliToServer::SessionStart {
        session_id: w.project,
        project_id: Some(w.project),
        machine_id: Some(machine),
        working_dir: Some("/work/project".to_string()),
        hostname: Some(host.to_string()),
        git_remote: None,
        git_remote_url: None,
        pane_type: None,
        panes: Some(panes),
    })
    .await;
    // Echoed once everything before it is handled.
    cli.send(&CliToServer::Heartbeat).await;
    let frames = cli
        .until("the session to start", |frame| {
            matches!(frame, ServerToCli::Heartbeat)
        })
        .await;
    assert!(w
        .state
        .sessions
        .instance_on_machine(&w.project, &machine)
        .is_some());
    (cli, frames)
}

pub(super) fn tab(pane_id: u32, machine: Uuid, codex_instance: Option<&str>) -> PaneConfig {
    let mut pane = PaneConfig::defaults().remove(0);
    pane.pane_id = pane_id;
    pane.provider = Provider::Codex;
    pane.kind = PaneKind::Terminal;
    pane.mode = PaneMode::Interactive;
    pane.machine_id = Some(machine);
    pane.hostname = Some(HERE.to_string());
    pane.codex_instance = codex_instance.map(str::to_string);
    pane
}

fn new_tab(
    w: &World,
    request: &str,
    machine_id: Option<Uuid>,
    provider: Provider,
    kind: PaneKind,
    codex_instance: Option<&str>,
) -> WebToServer {
    WebToServer::AddPane {
        session_id: Some(w.project),
        provider,
        mode: PaneMode::Interactive,
        label: None,
        prompt: None,
        model: None,
        isolated_worktree: false,
        role: None,
        goal: None,
        backstory: None,
        plan_review_mode: Default::default(),
        managed: false,
        kind,
        machine_id,
        request_id: Some(request.to_string()),
        codex_instance: codex_instance.map(str::to_string),
    }
}

/// The last word on `request`: the pane id, or why there is none.
async fn outcome(viewer: &mut Viewer, request: &str) -> Result<u32, String> {
    let frame = viewer
        .next(&format!("the outcome of {request}"), |frame| {
            matches!(frame, ServerToWeb::AddPaneResult { request_id, status, .. }
                if request_id == request && *status != AddPaneStatus::Starting)
        })
        .await;
    match frame {
        ServerToWeb::AddPaneResult {
            status: AddPaneStatus::Routed,
            pane_id,
            ..
        } => Ok(pane_id.unwrap()),
        ServerToWeb::AddPaneResult { error, .. } => Err(error.unwrap()),
        _ => unreachable!(),
    }
}

/// Every pane frame queued for `cli` before now.
async fn pane_frames(w: &World, cli: &mut Cli) -> Vec<ServerToCli> {
    cli.send(&CliToServer::Heartbeat).await;
    let frames = cli
        .until("the heartbeat's echo", |frame| {
            matches!(frame, ServerToCli::Heartbeat)
        })
        .await;
    assert!(!w.server.is_finished());
    frames
        .into_iter()
        .filter(|frame| {
            matches!(
                frame,
                ServerToCli::AddPane { .. }
                    | ServerToCli::RebootPane { .. }
                    | ServerToCli::UpdatePaneModel { .. }
            )
        })
        .collect()
}

fn reports() -> Vec<CodexInstanceReport> {
    vec![
        signed_out(FREE),
        CodexInstanceReport {
            state: CodexSignInState::Unknown,
            ..signed_out(UNKNOWN)
        },
    ]
}

#[tokio::test]
async fn a_new_tab_on_an_instance_is_refused_in_each_documented_case() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let member = w.person("member").await;
    w.join_cluster("member", &[w.here]).await;
    let project_member = w.person("project-member").await;
    w.share_project(w.project, project_member).await;
    let mut cli = running(&w, w.here, HERE, CLI, vec![]).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    owner.attach(w.project).await;
    let here = Some(w.here);
    let codex = |request: &str, id: &str| {
        new_tab(
            &w,
            request,
            here,
            Provider::Codex,
            PaneKind::Terminal,
            Some(id),
        )
    };

    // The machine has not reported.
    owner.send(&codex("unreported", READY)).await;
    assert_eq!(
        outcome(&mut owner, "unreported").await,
        Err("zoo-005 has not reported its Codex instances yet. Try again in a moment.".to_string())
    );
    let mut instances = reports();
    // Signed in by the member: use is shared, so the owner may run on it.
    instances.push(signed_in(READY, Some(member)));
    daemon.report(instances).await;
    w.handled(&mut daemon, w.here, HERE).await;

    let signed_out = "This Codex login is signed out. Sign in to it, then open the tab.";
    let gone = "This Codex login no longer exists on this machine.";
    for (request, id, reason) in [
        ("signed-out", FREE, signed_out),
        ("unknown-state", UNKNOWN, signed_out),
        ("gone", "0000000000cf", gone),
        ("not-an-id", "../home", gone),
        ("empty", "", gone),
    ] {
        owner.send(&codex(request, id)).await;
        assert_eq!(
            outcome(&mut owner, request).await,
            Err(reason.to_string()),
            "{request}"
        );
        // The same without a machine: the primary runs it.
        let request = format!("{request}-primary");
        owner
            .send(&new_tab(
                &w,
                &request,
                None,
                Provider::Codex,
                PaneKind::Terminal,
                Some(id),
            ))
            .await;
        assert_eq!(outcome(&mut owner, &request).await, Err(reason.to_string()));
    }
    for provider in [
        Provider::Claude,
        Provider::Omp,
        Provider::Opencode,
        Provider::Deepseek,
    ] {
        let request = format!("{provider:?}");
        owner
            .send(&new_tab(
                &w,
                &request,
                here,
                provider,
                PaneKind::Terminal,
                Some(READY),
            ))
            .await;
        assert_eq!(
            outcome(&mut owner, &request).await,
            Err("Only a Codex tab can use a Codex login.".to_string())
        );
    }
    assert!(
        pane_frames(&w, &mut cli).await.is_empty(),
        "a refused tab reached the machine"
    );

    // On a login another person signed in, by everyone who may run tabs.
    let (mut shared, _) = w.viewer(project_member).await;
    shared.attach(w.project).await;
    for (viewer, request) in [(&mut owner, "by-the-owner"), (&mut shared, "by-a-user")] {
        viewer.send(&codex(request, READY)).await;
        outcome(viewer, request).await.unwrap();
        let frames = pane_frames(&w, &mut cli).await;
        let [ServerToCli::AddPane { pane_config, .. }] = &frames[..] else {
            panic!("expected one new pane, got {} frames", frames.len());
        };
        assert_eq!(pane_config.codex_instance.as_deref(), Some(READY));
        assert_eq!(pane_config.machine_id, here);
    }
    // Default is what it was.
    owner
        .send(&new_tab(
            &w,
            "default",
            here,
            Provider::Codex,
            PaneKind::Terminal,
            None,
        ))
        .await;
    outcome(&mut owner, "default").await.unwrap();
    let frames = pane_frames(&w, &mut cli).await;
    assert!(
        matches!(&frames[..], [ServerToCli::AddPane { pane_config, .. }]
        if pane_config.codex_instance.is_none())
    );

    // Someone who may not run tabs is told that, not what is on the machine.
    let stranger = w.person("stranger").await;
    let (mut stranger, _) = w.viewer(stranger).await;
    for (request, id) in [("stranger-1", READY), ("stranger-2", "0000000000cf")] {
        stranger.send(&codex(request, id)).await;
        assert_eq!(
            outcome(&mut stranger, request).await,
            Err("This project is unavailable or access was denied".to_string())
        );
    }
    assert!(pane_frames(&w, &mut cli).await.is_empty());
}

/// An older CLI ignores the field and would spend the owner's login.
#[tokio::test]
async fn a_new_tab_on_an_instance_is_refused_by_an_older_runtime() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_in(READY, Some(w.owner))]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let mut cli = running(&w, w.here, HERE, OLDER_CLI, vec![]).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    owner.attach(w.project).await;
    for (request, machine) in [("named", Some(w.here)), ("primary", None)] {
        owner
            .send(&new_tab(
                &w,
                request,
                machine,
                Provider::Codex,
                PaneKind::Terminal,
                Some(READY),
            ))
            .await;
        assert_eq!(
            outcome(&mut owner, request).await,
            Err(
                "zoo-005 runs an older APAS without Codex instances. Reboot zoo-005 to update it."
                    .to_string()
            )
        );
    }
    assert!(pane_frames(&w, &mut cli).await.is_empty());
}

/// Before a machine is started for a tab, and the project opened, the tab
/// must be one that can run there.
#[tokio::test]
async fn a_machine_is_not_started_for_a_tab_it_could_not_run() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    daemon.report(reports()).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    owner.attach(w.project).await;
    let request = |request: &str, provider, id: &str| {
        new_tab(
            &w,
            request,
            Some(w.here),
            provider,
            PaneKind::Terminal,
            Some(id),
        )
    };
    let starts = |frames: Vec<ServerToDaemon>| {
        frames
            .iter()
            .filter(|frame| matches!(frame, ServerToDaemon::StartProjectCli { .. }))
            .count()
    };
    for (name, provider, id, reason) in [
        (
            "signed-out",
            Provider::Codex,
            FREE,
            "This Codex login is signed out. Sign in to it, then open the tab.",
        ),
        (
            "gone",
            Provider::Codex,
            READY,
            "This Codex login no longer exists on this machine.",
        ),
        (
            "claude",
            Provider::Claude,
            READY,
            "Only a Codex tab can use a Codex login.",
        ),
    ] {
        owner.send(&request(name, provider, id)).await;
        assert_eq!(outcome(&mut owner, name).await, Err(reason.to_string()));
    }
    w.state
        .sessions
        .send_to_daemon(&w.here, ServerToDaemon::Heartbeat)
        .await;
    let frames = daemon
        .until("the marker", |frame| {
            matches!(frame, ServerToDaemon::Heartbeat)
        })
        .await;
    assert_eq!(starts(frames), 0);

    // One that can: the machine is started, and the tab goes to its runtime.
    daemon.report(vec![signed_in(READY, Some(w.owner))]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    owner.send(&request("ready", Provider::Codex, READY)).await;
    let start = daemon
        .next("the start", |frame| {
            matches!(frame, ServerToDaemon::StartProjectCli { .. })
        })
        .await;
    assert!(matches!(start, ServerToDaemon::StartProjectCli { .. }));
    let (mut cli, mut frames) = started(&w, w.here, HERE, CLI, vec![]).await;
    let pane_id = outcome(&mut owner, "ready").await.unwrap();
    // The tab goes out as soon as the runtime attaches, before or after the
    // frame that ended the wait above.
    frames.extend(pane_frames(&w, &mut cli).await);
    let added: Vec<_> = frames
        .into_iter()
        .filter_map(|frame| match frame {
            ServerToCli::AddPane { pane_config, .. } => Some(pane_config),
            _ => None,
        })
        .collect();
    let [pane_config] = &added[..] else {
        panic!("expected one tab, got {}", added.len());
    };
    assert_eq!(pane_config.pane_id, pane_id);
    assert_eq!(pane_config.codex_instance.as_deref(), Some(READY));
}

/// The agent that runs now is not ended for one that could not start.
#[tokio::test]
async fn an_agent_is_rebooted_only_while_its_instance_is_signed_in() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let mut instances = reports();
    instances.push(signed_in(READY, None));
    daemon.report(instances).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let panes = vec![
        tab(1, w.here, None),
        tab(2, w.here, Some(READY)),
        tab(3, w.here, Some(FREE)),
        tab(4, w.here, Some(UNKNOWN)),
        tab(5, w.here, Some("0000000000cf")),
    ];
    let mut cli = running(&w, w.here, HERE, CLI, panes).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    owner.attach(w.project).await;
    let signed_out =
        "This tab's Codex instance is signed out. Sign in to it, then reboot this tab's agent.";
    let gone = "This tab's Codex instance no longer exists on this machine. Close this tab and open a new one.";
    for (pane_id, refusal) in [
        (1, None),
        (2, None),
        (3, Some(signed_out)),
        (4, Some(signed_out)),
        (5, Some(gone)),
    ] {
        owner
            .send(&WebToServer::RebootPane {
                session_id: Some(w.project),
                pane_id,
            })
            .await;
        let errors: Vec<String> = owner
            .so_far()
            .await
            .into_iter()
            .filter_map(|frame| match frame {
                ServerToWeb::Error { message } => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(
            errors,
            refusal.map(str::to_string).into_iter().collect::<Vec<_>>()
        );
        let sent = pane_frames(&w, &mut cli).await;
        assert_eq!(sent.len(), usize::from(refusal.is_none()), "tab {pane_id}");
    }
}

/// Another provider has no use for the instance, and switching back gives the
/// machine's own login. A change of model alone keeps it.
#[tokio::test]
async fn switching_a_tab_to_another_provider_clears_its_instance() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_in(READY, None)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let mut cli = running(&w, w.here, HERE, CLI, vec![tab(2, w.here, Some(READY))]).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    owner.attach(w.project).await;
    let instance_of_tab = || {
        w.state
            .sessions
            .get_session_panes(&w.project)
            .into_iter()
            .find(|pane| pane.pane_id == 2)
            .map(|pane| (pane.provider, pane.codex_instance))
            .unwrap()
    };
    for (provider, expected) in [
        (Provider::Codex, Some(READY.to_string())),
        (Provider::Claude, None),
        (Provider::Codex, None),
    ] {
        owner
            .send(&WebToServer::UpdatePaneModel {
                session_id: Some(w.project),
                pane_id: 2,
                provider: Some(provider),
                model: None,
            })
            .await;
        owner.so_far().await;
        assert_eq!(pane_frames(&w, &mut cli).await.len(), 1);
        assert_eq!(instance_of_tab(), (provider, expected));
    }
}

fn weekly(model: Option<&str>) -> shared::UsageLimits {
    limits("weekly", model)
}

fn limits(window: &str, model: Option<&str>) -> shared::UsageLimits {
    shared::UsageLimits {
        five_hour: None,
        seven_day: None,
        fetched_at: None,
        usage_limited: Some(shared::UsageLimited {
            window: window.to_string(),
            resets_at: None,
            model: model.map(str::to_string),
        }),
    }
}

/// Each tab's instance and limiting window, from the session list of the web
/// and from the bootstrap of the native app, which must agree.
async fn listed_limits(
    w: &World,
    viewer: &mut Viewer,
    account: Uuid,
    session: Uuid,
) -> Vec<(u32, Option<String>, Option<String>)> {
    viewer.send(&WebToServer::ListSessions).await;
    let frame = viewer
        .next("the session list", |frame| {
            matches!(frame, ServerToWeb::Sessions { .. })
        })
        .await;
    let ServerToWeb::Sessions { sessions } = frame else {
        unreachable!()
    };
    let read = |panes: &[shared::MobilePaneSummary]| -> Vec<_> {
        panes
            .iter()
            .map(|pane| {
                (
                    pane.pane_id,
                    pane.codex_instance.clone(),
                    pane.usage_limited
                        .as_ref()
                        .map(|limit| limit.window.clone()),
                )
            })
            .collect()
    };
    let web = read(
        &sessions
            .iter()
            .find(|listed| listed.id == session)
            .expect("the session is listed")
            .panes,
    );
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{}/mobile/v1/bootstrap", w.address))
        .bearer_auth(w.token(account))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let text = response.text().await.unwrap();
    viewer.raw.push_str(&text);
    let bootstrap: shared::MobileBootstrapResponse = serde_json::from_str(&text).unwrap();
    let native = bootstrap
        .sessions
        .iter()
        .find(|listed| listed.session.id == session)
        .expect("the session is in the bootstrap");
    assert_eq!(read(&native.session.panes), web);
    web
}

/// A tab on an instance spends that instance's login, so the limit of the
/// machine's own login says nothing about it, and the other way round.
#[tokio::test]
async fn a_tab_on_an_instance_never_shows_the_default_logins_limit() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    const LIMITED: &str = "0000000000c5";
    const SCOPED: &str = "0000000000c6";
    daemon
        .report(vec![
            signed_in(READY, None),
            CodexInstanceReport {
                limits: Some(weekly(None)),
                ..signed_in(LIMITED, None)
            },
            CodexInstanceReport {
                limits: Some(weekly(Some("o9"))),
                ..signed_in(SCOPED, None)
            },
            // What a signed-out one reports is of a login that is gone.
            CodexInstanceReport {
                limits: Some(weekly(None)),
                ..signed_out(FREE)
            },
        ])
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    let mut claude = tab(7, w.here, Some(LIMITED));
    claude.provider = Provider::Claude;
    let mut cli = running(
        &w,
        w.here,
        HERE,
        CLI,
        vec![
            tab(1, w.here, None),
            tab(2, w.here, Some(READY)),
            tab(3, w.here, Some(LIMITED)),
            tab(4, w.here, Some(SCOPED)),
            tab(5, w.here, Some(FREE)),
            tab(6, w.here, Some("0000000000cf")),
            claude,
        ],
    )
    .await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let expected = |default: Option<&str>| {
        let row = |pane_id, id: Option<&str>, limit: Option<&str>| {
            (pane_id, id.map(str::to_string), limit.map(str::to_string))
        };
        vec![
            row(1, None, default),
            row(2, Some(READY), None),
            row(3, Some(LIMITED), Some("weekly")),
            row(4, Some(SCOPED), None),
            row(5, Some(FREE), None),
            row(6, Some("0000000000cf"), None),
            row(7, Some(LIMITED), None),
        ]
    };
    assert_eq!(
        listed_limits(&w, &mut owner, w.owner, w.project).await,
        expected(None),
        "an instance's limit is not the machine's own login's"
    );

    // The runtime reports the machine's own Codex login as blocked.
    cli.send(&CliToServer::UsageLimits {
        provider: Provider::Codex,
        limits: limits("5-hour", None),
    })
    .await;
    pane_frames(&w, &mut cli).await;
    assert_eq!(
        listed_limits(&w, &mut owner, w.owner, w.project).await,
        expected(Some("5-hour"))
    );

    // Not running there now: no tab has a limit to show.
    drop(cli);
    eventually("the runtime to be gone", || {
        w.state
            .sessions
            .instance_on_machine(&w.project, &w.here)
            .is_none()
    })
    .await;
    assert!(listed_limits(&w, &mut owner, w.owner, w.project)
        .await
        .iter()
        .all(|(_, _, limit)| limit.is_none()));
}

/// A session list names the instance by its id alone. Its limit is shown to
/// people who may see the instance, and its name, its login's label and the
/// people behind it to nobody.
#[tokio::test]
async fn a_session_list_tells_nothing_about_an_instance_the_viewer_may_not_see() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    // Somebody else's project on the owner's machine. Its member reads it but
    // may not use the machine, so they may not see its instances.
    let hosted_owner = w.person("other").await;
    let reader = w.person("reader").await;
    let hosted = w.project_of(hosted_owner, w.owner).await;
    w.state
        .db
        .add_project_member(
            &hosted_owner.to_string(),
            &hosted.to_string(),
            &reader.to_string(),
        )
        .await
        .unwrap();
    w.state
        .db
        .add_project_cluster_placement(
            &hosted.to_string(),
            &w.owner.to_string(),
            &w.owner.to_string(),
            "test",
        )
        .await
        .unwrap();
    daemon
        .send(&DaemonToServer::Heartbeat {
            projects: vec![listed(&w.project), listed(&hosted)],
        })
        .await;
    daemon
        .report(vec![CodexInstanceReport {
            limits: Some(weekly(None)),
            ..signed_in(READY, Some(w.owner))
        }])
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut cli, _) = register_cli(&w, w.owner, CLI).await;
    cli.send(&CliToServer::SessionStart {
        session_id: hosted,
        project_id: Some(hosted),
        machine_id: Some(w.here),
        working_dir: Some("/work/hosted".to_string()),
        hostname: Some(HERE.to_string()),
        git_remote: None,
        git_remote_url: None,
        pane_type: None,
        panes: Some(vec![tab(1, w.here, Some(READY)), tab(2, w.here, None)]),
    })
    .await;
    // The machine's own login is blocked too, for another reason.
    cli.send(&CliToServer::UsageLimits {
        provider: Provider::Codex,
        limits: limits("5-hour", None),
    })
    .await;
    pane_frames(&w, &mut cli).await;
    assert!(w
        .state
        .sessions
        .instance_on_machine(&hosted, &w.here)
        .is_some());

    let (mut viewer, _) = w.viewer(reader).await;
    viewer.attach(hosted).await;
    assert_eq!(
        listed_limits(&w, &mut viewer, reader, hosted).await,
        vec![
            (1, Some(READY.to_string()), None),
            (2, None, Some("5-hour".to_string())),
        ]
    );
    for value in [NAME, CHATGPT_EMAIL, "owner@apas.example", "weekly"] {
        assert!(!viewer.raw.contains(value), "{value} went out");
    }

    // With the machine they may see it, limit included, and a list still has
    // no name or account in it. An older client gets the same list.
    w.join_cluster("reader", &[w.here]).await;
    let (mut older, _, _) = w.viewer_with(reader, OLDER_WEB).await;
    assert_eq!(
        listed_limits(&w, &mut older, reader, hosted).await,
        vec![
            (1, Some(READY.to_string()), Some("weekly".to_string())),
            (2, None, Some("5-hour".to_string())),
        ]
    );
    for value in [NAME, CHATGPT_EMAIL] {
        assert!(!older.raw.contains(value), "{value} went out");
    }
}
