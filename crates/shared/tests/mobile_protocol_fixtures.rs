use shared::{
    AddPaneStatus, CodeEvent, JobApiError, JobEventsResponse, JobMutationReceipt, MutationKind,
    ServerToWeb, WebToServer,
};
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packages/protocol/fixtures")
}

#[test]
fn golden_mobile_fixtures_match_rust_wire_types() {
    for entry in std::fs::read_dir(fixtures_dir()).expect("read protocol fixtures") {
        let path = entry.expect("fixture entry").path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy();
        let json = std::fs::read_to_string(&path).expect("read fixture");
        if name.starts_with("web-") {
            serde_json::from_str::<WebToServer>(&json)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        } else if name.starts_with("server-") {
            serde_json::from_str::<ServerToWeb>(&json)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        } else if name == "code-event.json" {
            serde_json::from_str::<CodeEvent>(&json)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        } else if name == "job-receipt.json" {
            serde_json::from_str::<JobMutationReceipt>(&json)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        } else if name == "job-events.json" {
            serde_json::from_str::<JobEventsResponse>(&json)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        } else if name == "job-error.json" {
            serde_json::from_str::<JobApiError>(&json)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        } else {
            panic!("unclassified protocol fixture: {}", path.display());
        }
    }
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(fixtures_dir().join(name)).expect("read fixture")
}

fn web(name: &str) -> WebToServer {
    serde_json::from_str(&fixture(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

fn server(name: &str) -> ServerToWeb {
    serde_json::from_str(&fixture(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

/// Both sides ignore unknown keys, so a misspelled optional field would still
/// pass the generic check above. Pin that the multi-machine fixtures really
/// carry the fields they exist to exercise.
#[test]
fn multi_machine_fixtures_populate_the_new_fields() {
    match web("web-add-pane-targeted.json") {
        WebToServer::AddPane {
            machine_id,
            request_id,
            ..
        } => {
            assert!(machine_id.is_some());
            assert_eq!(request_id.as_deref(), Some("add-pane-1"));
        }
        other => panic!("unexpected {other:?}"),
    }
    match web("web-cli-lifecycle-request-targeted.json") {
        WebToServer::CliLifecycleRequest {
            machine_id,
            operation,
            ..
        } => {
            assert!(machine_id.is_some());
            assert!(operation.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }
    match web("web-create-project-instance-join.json") {
        WebToServer::CreateProjectInstance {
            join_project_id, ..
        } => assert!(join_project_id.is_some()),
        other => panic!("unexpected {other:?}"),
    }
    assert!(matches!(
        web("web-forget-machine-panes.json"),
        WebToServer::ForgetMachinePanes { .. }
    ));

    match server("server-add-pane-starting.json") {
        ServerToWeb::AddPaneResult {
            status,
            machine_id,
            pane_id,
            error,
            ..
        } => {
            assert_eq!(status, AddPaneStatus::Starting);
            assert!(machine_id.is_some());
            assert_eq!((pane_id, error), (None, None));
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-add-pane-failed.json") {
        ServerToWeb::AddPaneResult { status, error, .. } => {
            assert_eq!(status, AddPaneStatus::Failed);
            assert!(error.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-session-instances.json") {
        ServerToWeb::SessionInstances { instances, .. } => {
            assert_eq!(instances.len(), 2);
            assert_eq!(
                instances.iter().filter(|instance| instance.primary).count(),
                1
            );
            assert!(instances
                .iter()
                .all(|instance| instance.machine_id.is_some()));
            assert_eq!(
                instances
                    .iter()
                    .map(|instance| instance.runtime_access)
                    .collect::<Vec<_>>(),
                vec![Some(true), Some(false)]
            );
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-session-instances-legacy.json") {
        ServerToWeb::SessionInstances { instances, .. } => {
            assert_eq!(instances.len(), 1);
            assert!(instances[0].primary);
            assert_eq!(instances[0].machine_id, None);
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-cli-lifecycle-inventory-instance.json") {
        ServerToWeb::CliLifecycleInventory {
            machine_id,
            inventory,
            ..
        } => {
            assert!(machine_id.is_some());
            assert_eq!(inventory.panes.len(), 1);
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-cli-lifecycle-status-instance.json") {
        ServerToWeb::CliLifecycleStatus { machine_id, .. } => assert!(machine_id.is_some()),
        other => panic!("unexpected {other:?}"),
    }
    for name in [
        "web-start-machine-project-cli-all.json",
        "web-stop-machine-project-cli-all.json",
    ] {
        match web(name) {
            WebToServer::StartMachineProjectCli { all_instances, .. }
            | WebToServer::StopMachineProjectCli { all_instances, .. } => {
                assert!(all_instances, "{name}")
            }
            other => panic!("{name}: unexpected {other:?}"),
        }
    }
    match server("server-pane-list-instances.json") {
        ServerToWeb::PaneList { panes, .. } => {
            assert_eq!(panes.len(), 2);
            assert!(panes
                .iter()
                .all(|pane| pane.machine_id.is_some() && pane.hostname.is_some()));
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-sessions-instances.json") {
        ServerToWeb::Sessions { sessions } => {
            assert_eq!(sessions[0].instances.len(), 2);
            assert_eq!(sessions[0].instances[0].runtime_access, Some(true));
            assert!(sessions[0]
                .panes
                .iter()
                .all(|pane| pane.machine_id.is_some() && pane.hostname.is_some()));
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-machines-instances.json") {
        ServerToWeb::Machines { machines } => {
            assert!(machines[0].project_instances_available);
            assert!(machines[0].daemon_connected);
            assert!(machines[0].projects[0].git_remote.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }
    match server("server-mutation-ack-input.json") {
        ServerToWeb::MutationAck {
            request_id,
            mutation,
            accepted,
            error,
            question_pending,
            ..
        } => {
            assert_eq!(mutation, MutationKind::Input);
            assert_eq!(request_id, "msg-1");
            assert!(!accepted);
            assert!(error.is_some());
            assert_eq!(question_pending, None);
        }
        other => panic!("unexpected {other:?}"),
    }
}

/// The autopilot fixtures carry what they exist to exercise: a start with its
/// limits, a state with its condition, and a pane summary without a prompt.
#[test]
fn autopilot_fixtures_populate_the_new_fields() {
    use shared::{
        AutopilotAction, AutopilotLimit, AutopilotReceiptOutcome, AutopilotRepeat,
        AutopilotSupport,
    };

    match web("web-control-pane-autopilot-start.json") {
        WebToServer::ControlPaneAutopilot {
            pane_id,
            request_id,
            action,
            ..
        } => {
            assert_eq!(pane_id, 4);
            assert_eq!(request_id, "autopilot-1");
            let shared::AutopilotCommand::Start { spec } = action.validate().unwrap() else {
                panic!("expected a start");
            };
            assert_eq!(spec.repeat, AutopilotRepeat::Every { seconds: 900 });
            assert_eq!(spec.iteration_limit, AutopilotLimit::AtMost { value: 20 });
            assert_eq!(spec.time_limit, AutopilotLimit::None);
        }
        other => panic!("expected ControlPaneAutopilot, got {other:?}"),
    }
    assert!(matches!(
        web("web-control-pane-autopilot-stop.json"),
        WebToServer::ControlPaneAutopilot {
            action: AutopilotAction::Stop {
                autopilot_id: Some(_),
                now: true
            },
            ..
        }
    ));
    assert!(matches!(
        web("web-control-pane-autopilot-resume.json"),
        WebToServer::ControlPaneAutopilot {
            action: AutopilotAction::Resume { .. },
            ..
        }
    ));

    match server("server-pane-autopilot-receipt.json") {
        ServerToWeb::PaneAutopilotReceipt {
            outcome, reason, ..
        } => {
            assert_eq!(outcome, AutopilotReceiptOutcome::Refused);
            assert!(reason.is_some());
        }
        other => panic!("expected PaneAutopilotReceipt, got {other:?}"),
    }
    match server("server-pane-autopilot-state.json") {
        ServerToWeb::PaneAutopilotState {
            support,
            state,
            reported_at,
            ..
        } => {
            assert_eq!(support, AutopilotSupport::Supported);
            assert!(reported_at.is_some());
            let state = state.expect("state");
            let autopilot = state.autopilot.as_ref().expect("autopilot");
            assert_eq!(autopilot.iterations, 2);
            assert_eq!(autopilot.condition.kind, "waiting");
            assert!(autopilot.next_iteration_at.is_some());
            assert!(autopilot.deadline.is_none());
            let goal = state.omp_modes.as_ref().and_then(|modes| modes.goal.as_ref());
            assert_eq!(goal.map(|goal| goal.status.as_str()), Some("paused"));
        }
        other => panic!("expected PaneAutopilotState, got {other:?}"),
    }
    match server("server-pane-autopilot-state-ended.json") {
        ServerToWeb::PaneAutopilotState { state, .. } => {
            let ended = state.and_then(|state| state.last_ended).expect("ended");
            assert_eq!(ended.reason, "conversation_changed");
            assert_eq!(ended.spec.iteration_limit, AutopilotLimit::None);
        }
        other => panic!("expected PaneAutopilotState, got {other:?}"),
    }
    assert!(matches!(
        server("server-pane-autopilot-state-unavailable.json"),
        ServerToWeb::PaneAutopilotState {
            support: AutopilotSupport::InstanceUpdateRequired,
            state: None,
            ..
        }
    ));

    let ServerToWeb::Sessions { sessions } = server("server-sessions-autopilot.json") else {
        panic!("expected Sessions");
    };
    let panes = &sessions[0].panes;
    let summary = panes[0].autopilot.as_ref().expect("autopilot summary");
    assert_eq!(summary.support, AutopilotSupport::Supported);
    assert_eq!(summary.condition.as_deref(), Some("waiting"));
    assert_eq!(summary.iteration_limit, Some(20));
    assert_eq!(
        panes[1].autopilot.as_ref().map(|summary| summary.support),
        Some(AutopilotSupport::NeedsAgentReboot)
    );
    assert!(!fixture("server-sessions-autopilot.json").contains("prompt"));
}

/// The saved-prompt fixtures carry what they exist to exercise: each kind of
/// change with its fields, a list with its default, and an unreadable list.
/// Every change the web fixtures send is one the validation accepts against
/// the listed prompts.
#[test]
fn autopilot_prompt_fixtures_populate_the_new_fields() {
    use shared::{validate_autopilot_prompt_change, AutopilotPromptChange, AutopilotReceiptOutcome};

    let ServerToWeb::ProjectAutopilotPrompts {
        prompts,
        default,
        unreadable,
        ..
    } = server("server-project-autopilot-prompts.json")
    else {
        panic!("expected ProjectAutopilotPrompts");
    };
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[0].name, "Nightly review");
    assert_eq!(prompts[1].updated_at, "2026-11-14T09:05:00Z");
    assert!(prompts[1].prompt.contains('\n'));
    assert_eq!(default.as_deref(), Some("Nightly review"));
    assert!(!unreadable);

    assert!(matches!(
        server("server-project-autopilot-prompts-unreadable.json"),
        ServerToWeb::ProjectAutopilotPrompts {
            ref prompts,
            default: None,
            unreadable: true,
            ..
        } if prompts.is_empty()
    ));

    match server("server-autopilot-prompts-receipt.json") {
        ServerToWeb::AutopilotPromptsReceipt {
            request_id,
            outcome,
            reason,
            ..
        } => {
            assert_eq!(request_id, "prompts-1");
            assert_eq!(outcome, AutopilotReceiptOutcome::Refused);
            assert!(reason.is_some());
        }
        other => panic!("expected AutopilotPromptsReceipt, got {other:?}"),
    }

    let change = |name: &str| match web(name) {
        WebToServer::UpdateAutopilotPrompts {
            request_id, change, ..
        } => {
            assert!(request_id.starts_with("prompts-"));
            change
        }
        other => panic!("expected UpdateAutopilotPrompts, got {other:?}"),
    };
    let save = change("web-update-autopilot-prompts-save.json");
    assert!(matches!(
        &save,
        AutopilotPromptChange::Save { name, replace: true, .. } if name == "Nightly review"
    ));
    let delete = change("web-update-autopilot-prompts-delete.json");
    assert!(matches!(&delete, AutopilotPromptChange::Delete { name } if name == "Nightly review"));
    let set_default = change("web-update-autopilot-prompts-set-default.json");
    assert!(matches!(
        &set_default,
        AutopilotPromptChange::SetDefault { name: Some(name) } if name == "Nightly review"
    ));
    let clear_default = change("web-update-autopilot-prompts-clear-default.json");
    assert_eq!(clear_default, AutopilotPromptChange::SetDefault { name: None });
    for change in [&save, &delete, &set_default, &clear_default] {
        assert_eq!(
            validate_autopilot_prompt_change(change, &prompts, default.as_deref()),
            Ok(()),
            "{change:?}"
        );
    }
}

/// The open-state fixtures carry what they exist to exercise: a recorded
/// state with who set it, a project that is not recorded, every part a
/// machine can have, and session and machine entries with and without the
/// server-filled fields.
#[test]
fn open_state_fixtures_populate_the_new_fields() {
    use shared::{MachinePart, OpenStateSetKind, ProjectOpenState};

    let parts = |name: &str| match server(name) {
        ServerToWeb::ProjectOpenState {
            project_id,
            state,
            set_by,
            set_kind,
            set_at,
            machines,
        } => {
            assert_eq!(project_id, "30000000-0000-4000-8000-000000000001", "{name}");
            (state, set_by, set_kind, set_at, machines)
        }
        other => panic!("{name}: expected ProjectOpenState, got {other:?}"),
    };

    let (state, set_by, set_kind, set_at, machines) = parts("server-project-open-state.json");
    assert_eq!(state, Some(ProjectOpenState::Open));
    assert_eq!(set_by.as_deref(), Some("owner@example.com"));
    assert_eq!(set_kind, Some(OpenStateSetKind::Request));
    assert_eq!(set_at.as_deref(), Some("2026-11-16T05:00:00Z"));
    assert_eq!(
        machines.iter().map(|machine| machine.part).collect::<Vec<_>>(),
        vec![MachinePart::Running, MachinePart::WaitingOffline]
    );
    assert!(machines.iter().all(|machine| machine.machine_id.is_some()));
    assert!(machines.iter().all(|machine| machine.owns_tabs));
    assert_eq!(
        machines.iter().map(|machine| machine.connected).collect::<Vec<_>>(),
        vec![true, false]
    );

    let (state, _, _, _, machines) = parts("server-project-open-state-refused.json");
    assert_eq!(state, Some(ProjectOpenState::Open));
    assert_eq!(
        machines.iter().map(|machine| machine.part).collect::<Vec<_>>(),
        vec![MachinePart::Starting, MachinePart::NotStarted]
    );
    assert_eq!(machines[0].reason, None);
    assert!(machines[1]
        .reason
        .as_deref()
        .is_some_and(|reason| reason.contains("older APAS")));

    let (state, set_by, set_kind, set_at, machines) =
        parts("server-project-open-state-closed.json");
    assert_eq!(state, Some(ProjectOpenState::Closed));
    assert_eq!(set_by, None);
    assert_eq!(set_kind, Some(OpenStateSetKind::Administrative));
    assert!(set_at.is_some());
    assert_eq!(
        machines.iter().map(|machine| machine.part).collect::<Vec<_>>(),
        vec![MachinePart::StillRunning, MachinePart::NotStarted]
    );

    let (state, set_by, set_kind, set_at, machines) =
        parts("server-project-open-state-not-recorded.json");
    assert_eq!((state, set_by, set_kind, set_at), (None, None, None, None));
    assert_eq!(machines[0].part, MachinePart::Running);
    assert_eq!(machines[1].machine_id, None);
    assert_eq!(machines[1].hostname, "laptop");
    assert_eq!(machines[1].part, MachinePart::NotStarted);

    let ServerToWeb::Sessions { sessions } = server("server-sessions-open-state.json") else {
        panic!("expected Sessions");
    };
    assert_eq!(
        sessions.iter().map(|session| session.open_state).collect::<Vec<_>>(),
        vec![
            Some(ProjectOpenState::Open),
            Some(ProjectOpenState::Closed),
            None
        ]
    );
    // The entries from before the field still read as not recorded.
    let ServerToWeb::Sessions { sessions } = server("server-sessions.json") else {
        panic!("expected Sessions");
    };
    assert_eq!(sessions[0].open_state, None);

    let ServerToWeb::Machines { machines } = server("server-machines-open-state.json") else {
        panic!("expected Machines");
    };
    let projects = &machines[0].projects;
    assert_eq!(projects.len(), 4);
    assert_eq!(projects[0].open_state, Some(ProjectOpenState::Open));
    assert_eq!(projects[0].part, Some(MachinePart::NotStarted));
    assert_eq!(projects[0].part_reason, projects[0].last_error);
    assert!(projects[0].part_reason.is_some());
    assert_eq!(
        projects[0]
            .other_hosts
            .iter()
            .map(|host| (
                host.hostname.as_str(),
                host.connected,
                host.running,
                host.owns_tabs
            ))
            .collect::<Vec<_>>(),
        vec![("zoo-005", true, true, true), ("laptop", false, false, true)]
    );
    assert!(projects[0]
        .other_hosts
        .iter()
        .all(|host| host.hostname != machines[0].machine.hostname));
    assert_eq!(projects[1].open_state, Some(ProjectOpenState::Closed));
    assert_eq!(projects[1].part, None);
    assert_eq!(projects[2].open_state, None);
    assert_eq!(projects[2].part, Some(MachinePart::Running));
    assert_eq!(
        (
            projects[3].open_state,
            projects[3].part,
            projects[3].part_reason.as_deref(),
            projects[3].other_hosts.len()
        ),
        (None, None, None, 0)
    );
    let ServerToWeb::Machines { machines } = server("server-machines-instances.json") else {
        panic!("expected Machines");
    };
    assert_eq!(machines[0].projects[0].open_state, None);
    assert_eq!(machines[0].projects[0].part, None);
}

/// The Codex instance fixtures carry what they exist to exercise: a login
/// another person signed in, a signed-out one, the viewer's own code, access
/// that ended, a refusal, and requests the shared rules accept.
#[test]
fn codex_instance_fixtures_populate_the_new_fields() {
    use shared::{
        is_codex_instance_id, normalize_codex_instance_name, CodexInstanceAction, CodexSignInState,
        CODEX_SIGN_IN_NOTICE_VERSION, CODEX_VERIFICATION_URL_PREFIX,
    };

    let view = |name: &str| match server(name) {
        ServerToWeb::CodexInstances { view, .. } => *view,
        other => panic!("{name}: expected CodexInstances, got {other:?}"),
    };
    let shown = view("server-codex-instances.json");
    assert!(shown.accessible && shown.online && shown.supported);
    assert!(!shown.is_owner && !shown.can_add);
    assert!(shown.owner_email.is_some());
    // A malformed entry would be dropped without an error.
    let [theirs, signed_out, mine] = shown.instances.as_slice() else {
        panic!("expected three instances, got {}", shown.instances.len());
    };
    for instance in &shown.instances {
        assert!(is_codex_instance_id(&instance.instance_id));
        assert_eq!(
            normalize_codex_instance_name(&instance.name),
            Ok(instance.name.clone())
        );
    }
    assert_eq!(theirs.state, CodexSignInState::SignedIn);
    assert!(theirs.signed_in_by_email.is_some() && !theirs.signed_in_by_me);
    assert!(theirs.signed_in_at.is_some());
    let account = theirs.account.as_ref().expect("account");
    assert!(account.email.is_some() && account.plan.is_some());
    let limits = theirs.limits.as_ref().expect("limits");
    assert!(limits.five_hour.is_some() && limits.seven_day.is_some());
    assert_eq!(theirs.running_tabs, 2);
    assert!(!theirs.can_sign_in && !theirs.can_sign_out);
    assert_eq!(signed_out.state, CodexSignInState::SignedOut);
    assert!(signed_out.can_sign_in && signed_out.signing_in.is_none());
    let signing_in = mine.signing_in.as_ref().expect("signing in");
    assert!(signing_in.mine && mine.can_cancel);
    let code = signing_in.code.as_ref().expect("code");
    assert!(code
        .verification_url
        .starts_with(CODEX_VERIFICATION_URL_PREFIX));
    assert!(!format!("{:?}", server("server-codex-instances.json")).contains(&code.user_code));

    let ended = view("server-codex-instances-inaccessible.json");
    assert!(!ended.accessible && ended.instances.is_empty());
    assert_eq!(ended.owner_email, None);

    match server("server-codex-instance-receipt.json") {
        ServerToWeb::CodexInstanceReceipt {
            request_id,
            accepted,
            reason,
            instance_id,
            ..
        } => {
            assert_eq!(request_id, "codex-instance-1");
            assert!(!accepted);
            assert!(reason.is_some());
            assert_eq!(instance_id.as_ref(), Some(&signed_out.instance_id));
        }
        other => panic!("expected CodexInstanceReceipt, got {other:?}"),
    }

    let request = |name: &str| match web(name) {
        WebToServer::ChangeCodexInstance {
            session_id, action, ..
        } => (session_id, action),
        other => panic!("{name}: expected ChangeCodexInstance, got {other:?}"),
    };
    let (session_id, action) = request("web-change-codex-instance-sign-in.json");
    assert!(session_id.is_some());
    assert_eq!(
        action,
        CodexInstanceAction::SignIn {
            instance_id: signed_out.instance_id.clone(),
            notice: CODEX_SIGN_IN_NOTICE_VERSION,
        }
    );
    let (session_id, action) = request("web-change-codex-instance-add.json");
    assert_eq!(session_id, None);
    assert_eq!(
        action,
        CodexInstanceAction::Add {
            name: theirs.name.clone(),
        }
    );

    // Two Codex tabs, and only the one on a named instance says so.
    match server("server-sessions-codex-instance.json") {
        ServerToWeb::Sessions { sessions } => {
            let [on_default, named] = &sessions[0].panes[..] else {
                panic!("expected two tabs");
            };
            assert_eq!(on_default.codex_instance, None);
            assert_eq!(named.codex_instance.as_ref(), Some(&theirs.instance_id));
            assert_eq!(named.usage_limited.as_ref().unwrap().window, "weekly");
        }
        other => panic!("expected Sessions, got {other:?}"),
    }

    match web("web-add-pane-codex-instance.json") {
        WebToServer::AddPane {
            codex_instance,
            machine_id,
            ..
        } => {
            assert_eq!(codex_instance.as_ref(), Some(&theirs.instance_id));
            assert!(machine_id.is_some());
        }
        other => panic!("expected AddPane, got {other:?}"),
    }
}
