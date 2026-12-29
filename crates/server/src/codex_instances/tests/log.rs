//! The server's own log. In production it goes to the system journal, where
//! what people and agents write to each other does not belong, nor any secret.

use super::*;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use shared::{
    AutopilotAction, AutopilotLimit, AutopilotPromptChange, AutopilotReceiptOutcome,
    AutopilotRepeat, AutopilotStartRequest, AutopilotSupport, ClaudeStreamMessage,
    OmpQuestionAnswer, PaneTaskUpdate, PaneWorkSummaryGenerationResult, PaneWorkSummaryResultKind,
    PaneWorkSummaryStage, SavedAutopilotPrompt,
};
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// What the server logs while this is held.
pub(super) struct Log {
    written: Captured,
    _logging: tracing::subscriber::DefaultGuard,
    _second: tracing::Dispatch,
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Take the log at every level, as `RUST_LOG=trace` has it, with the server's
/// own caps.
pub(super) fn capture() -> Log {
    let written = Captured::default();
    let writer = written.clone();
    let subscriber = tracing_subscriber::registry()
        .with(crate::logging::without_message_contents("trace".into()))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone()),
        );
    Log {
        written,
        // The test's runtime has one thread, so this covers the server's
        // tasks. It also takes what libraries write with `log`, as the server
        // does: the WebSocket library does.
        _logging: subscriber.set_default(),
        // While only one subscriber exists, tracing decides whether a log line
        // is ever wanted from the thread that reaches it first. A test on
        // another thread has none, and would turn the line off for this one
        // too.
        _second: tracing::Dispatch::new(tracing_subscriber::registry()),
    }
}

impl Log {
    pub(super) fn text(&self) -> String {
        String::from_utf8(self.written.0.lock().unwrap().clone()).unwrap()
    }
}

/// What must stay out of the log, each with a name that says what it is.
#[derive(Default)]
struct Private(Vec<(String, String)>);

impl Private {
    /// A text for one field, unlike the text of every other one.
    fn text(&mut self, what: &str) -> String {
        let text = format!("quagga-{what}");
        self.keep(what, &text);
        text
    }

    fn keep(&mut self, what: &str, value: &str) {
        self.0.push((what.to_string(), value.to_string()));
    }

    fn logged(&self, log: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(_, value)| {
                log.contains(value) || in_base64(value).iter().any(|coded| log.contains(coded))
            })
            .map(|(what, _)| what.as_str())
            .collect()
    }
}

/// How `value` looks inside base64, wherever in the bytes it begins. The first
/// and last group also hold neighbouring bytes and are left out. Too little
/// is left of a short value to tell it from chance.
fn in_base64(value: &str) -> Vec<String> {
    if value.len() < 12 {
        return Vec::new();
    }
    (0..3)
        .map(|before| {
            let coded = BASE64.encode([&vec![0; before], value.as_bytes()].concat());
            coded[4..coded.len() - 4].to_string()
        })
        .collect()
}

#[test]
fn a_text_is_found_inside_base64() {
    let mut private = Private::default();
    let text = private.text("terminal-keys");
    for before in ["", " ", "  ", "\u{1b}[200~"] {
        let coded = BASE64.encode(format!("{before}{text}\u{1b}[201~"));
        assert_eq!(private.logged(&coded), ["terminal-keys"], "{coded}");
    }
    assert!(private
        .logged(&BASE64.encode("another text altogether"))
        .is_empty());
}

const AGENT: u32 = 11;
const CODEX_TAB: u32 = 12;
const OMP_TAB: u32 = 13;
const CLI: &[&str] = &[
    CODEX,
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
    shared::CLI_LIFECYCLE_CAPABILITY,
    shared::OMP_TERMINAL_CAPABILITY,
    shared::OMP_QUESTION_CAPABILITY,
    shared::OMP_TAB_AUTOPILOT_CAPABILITY,
    shared::PROJECT_AUTOPILOT_PROMPTS_CAPABILITY,
    shared::PANE_WORK_SUMMARY_CAPABILITY,
    shared::PANE_TASK_CAPABILITY,
];
const BROWSER: &[&str] = &[
    CODEX,
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
    shared::PROJECT_OPEN_STATE_CAPABILITY,
    shared::TAB_AUTOPILOT_CAPABILITY,
    shared::PROJECT_AUTOPILOT_PROMPTS_CAPABILITY,
    shared::PANE_WORK_SUMMARY_CAPABILITY,
];

/// A structured tab, a Codex terminal and an OMP terminal, each with every
/// text a person can give a tab.
fn panes(w: &World, private: &mut Private) -> Vec<PaneConfig> {
    [
        (AGENT, Provider::Claude, PaneKind::Agent),
        (CODEX_TAB, Provider::Codex, PaneKind::Terminal),
        (OMP_TAB, Provider::Omp, PaneKind::Terminal),
    ]
    .map(|(pane_id, provider, kind)| PaneConfig {
        provider,
        kind,
        label: Some(private.text(&format!("saved-label-{pane_id}"))),
        prompt: Some(private.text(&format!("saved-bot-prompt-{pane_id}"))),
        role: Some(private.text(&format!("saved-role-{pane_id}"))),
        goal: Some(private.text(&format!("saved-goal-{pane_id}"))),
        backstory: Some(private.text(&format!("saved-backstory-{pane_id}"))),
        ..super::tabs::tab(pane_id, w.here, None)
    })
    .to_vec()
}

fn stream(value: serde_json::Value) -> ClaudeStreamMessage {
    serde_json::from_value(value).expect("a stream message")
}

/// One question an agent asks through `tool_use_id`.
fn question(tool_use_id: &str, text: &str, option: &str) -> ClaudeStreamMessage {
    stream(serde_json::json!({
        "type": "assistant",
        "session_id": "provider",
        "message": { "content": [{
            "type": "tool_use",
            "id": tool_use_id,
            "name": "AskUserQuestion",
            "input": { "questions": [{
                "id": "choice",
                "question": text,
                "options": [{ "label": option }],
            }]},
        }]},
    }))
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap()
}

/// People and agents talk through the server for a while, over every path that
/// carries what they write, and some of it cannot be read. The log at its most
/// verbose keeps the events and their ids, and none of the words.
#[tokio::test]
async fn nothing_people_or_agents_write_is_logged() {
    let log = capture();
    let mut private = Private::default();
    let mut w = world().await;
    let member = w.person("member").await;
    let owner_token = w.token(w.owner);
    private.keep("account-token", &owner_token);
    let session_id = w.project;

    let mut daemon = w.daemon_here().await;
    let saved = panes(&w, &mut private);
    let mut cli = super::tabs::running(&w, w.here, HERE, CLI, saved).await;
    let (mut web, _, _) = w.viewer_with(w.owner, BROWSER).await;
    web.attach(session_id).await;

    // A person writes to the structured tab, and it answers.
    let typed = private.text("typed-message");
    web.send(&WebToServer::Input {
        session_id: Some(session_id),
        text: typed.clone(),
        pane_type: None,
        pane_id: Some(AGENT),
        client_msg_id: Some("message-1".to_string()),
    })
    .await;
    let input = cli
        .next("the message", |frame| {
            matches!(frame, ServerToCli::Input { .. })
        })
        .await;
    assert!(matches!(input, ServerToCli::Input { data, .. } if data == typed));
    cli.send(&CliToServer::UserInput {
        session_id,
        text: private.text("message-from-the-host"),
        pane_type: None,
        pane_id: Some(AGENT),
    })
    .await;
    cli.send(&CliToServer::Output {
        session_id,
        data: private.text("agent-output"),
        output_type: Default::default(),
        pane_type: None,
        pane_id: Some(AGENT),
    })
    .await;
    for message in [
        serde_json::json!({
            "type": "assistant",
            "session_id": "provider",
            "message": { "content": [
                { "type": "text", "text": private.text("agent-reply") },
                { "type": "tool_use", "id": "tool-1", "name": "Bash",
                  "input": { "command": private.text("agent-command") } },
            ]},
        }),
        serde_json::json!({
            "type": "user",
            "session_id": "provider",
            "message": { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "tool-1",
                  "content": private.text("command-output") },
            ]},
        }),
        serde_json::json!({
            "type": "result",
            "subtype": "success",
            "session_id": "provider",
            "result": private.text("agent-result"),
        }),
    ] {
        cli.send(&CliToServer::StreamMessage {
            session_id,
            message: stream(message),
            pane_type: None,
            pane_id: Some(AGENT),
        })
        .await;
    }
    // What the tab says it is doing quotes the command.
    cli.send(&CliToServer::PaneStatus {
        session_id,
        pane_type: Default::default(),
        pane_id: Some(AGENT),
        status: Some(format!("Running: {}", private.text("status-command"))),
    })
    .await;
    // For a session this runtime is not in.
    cli.send(&CliToServer::Output {
        session_id: Uuid::new_v4(),
        data: private.text("misdirected-output"),
        output_type: Default::default(),
        pane_type: None,
        pane_id: Some(AGENT),
    })
    .await;
    cli.send(&CliToServer::PlanReviewRequest {
        session_id,
        pane_id: AGENT,
        tool_use_id: "plan-1".to_string(),
        tool_name: "Edit".to_string(),
        input: serde_json::json!({ "new_string": private.text("reviewed-edit") }),
    })
    .await;
    cli.send(&CliToServer::PaneDiff {
        session_id,
        pane_id: AGENT,
        branch: None,
        base: None,
        diff: Some(private.text("diff")),
        error: Some(private.text("diff-error")),
    })
    .await;
    // `git` and `gh` repeat what a hook or a commit said.
    cli.send(&CliToServer::PrCreated {
        session_id,
        pane_id: AGENT,
        url: None,
        error: Some(private.text("pull-request-error")),
    })
    .await;

    // Questions and answers, of a structured tab and of an OMP tab.
    for (pane_id, tool_use_id) in [(AGENT, "tool-2"), (OMP_TAB, "omp:13:native:question")] {
        cli.send(&CliToServer::StreamMessage {
            session_id,
            message: question(
                tool_use_id,
                &private.text(&format!("question-{pane_id}")),
                &private.text(&format!("option-{pane_id}")),
            ),
            pane_type: None,
            pane_id: Some(pane_id),
        })
        .await;
        web.next("the question", |frame| {
            matches!(frame, ServerToWeb::StreamMessage { pane_id: Some(id), message, .. }
                if *id == pane_id
                    && serde_json::to_string(message).unwrap().contains(tool_use_id))
        })
        .await;
    }
    web.send(&WebToServer::AnswerQuestion {
        session_id: Some(session_id),
        tool_use_id: "tool-2".to_string(),
        pane_id: Some(AGENT),
        request_id: Some("answer-1".to_string()),
        answers: [(private.text("asked-again"), private.text("answer"))].into(),
    })
    .await;
    cli.next("the answer", |frame| {
        matches!(frame, ServerToCli::AnswerQuestion { .. })
    })
    .await;
    web.send(&WebToServer::AnswerOmpQuestion {
        session_id,
        pane_id: OMP_TAB,
        tool_use_id: "omp:13:native:question".to_string(),
        dialog_id: Uuid::new_v4(),
        request_id: "answer-2".to_string(),
        answers: vec![OmpQuestionAnswer {
            id: "choice".to_string(),
            selected_options: vec![private.text("chosen-option")],
            custom_input: Some(private.text("custom-answer")),
        }],
        cancel: false,
    })
    .await;
    cli.next("the OMP answer", |frame| {
        matches!(frame, ServerToCli::AnswerOmpQuestion { .. })
    })
    .await;
    cli.send(&CliToServer::OmpQuestionAnswerResult {
        session_id,
        pane_id: OMP_TAB,
        tool_use_id: "omp:13:native:question".to_string(),
        request_id: "answer-2".to_string(),
        accepted: false,
        pending: true,
        error: Some(private.text("answer-error")),
    })
    .await;

    // A terminal, both ways.
    let keys = BASE64.encode(private.text("terminal-keys"));
    web.send(&WebToServer::TerminalInput {
        session_id,
        pane_id: CODEX_TAB,
        data_b64: keys.clone(),
    })
    .await;
    cli.next(
        "the keys",
        |frame| matches!(frame, ServerToCli::TerminalInput { data_b64, .. } if *data_b64 == keys),
    )
    .await;
    web.send(&WebToServer::TerminalConversationInput {
        session_id,
        pane_id: CODEX_TAB,
        text: private.text("terminal-message"),
        client_msg_id: Some("message-2".to_string()),
    })
    .await;
    cli.next(
        "Enter",
        |frame| matches!(frame, ServerToCli::TerminalInput { data_b64, .. } if *data_b64 == BASE64.encode("\r")),
    )
    .await;
    let terminal = Uuid::new_v4();
    let shown = BASE64.encode(private.text("terminal-output"));
    // The second frame is cut off in the middle of a group.
    for (seq, data_b64) in [
        (1, shown.clone()),
        (2, shown[..shown.len() - 3].to_string()),
    ] {
        cli.send(&CliToServer::TerminalOutput {
            session_id,
            pane_id: CODEX_TAB,
            instance_id: Some(terminal),
            data_b64,
            seq,
        })
        .await;
    }

    // Prompts: a new tab, its role, autopilot, saved prompts and a CLI task.
    web.send(&WebToServer::AddPane {
        session_id: Some(session_id),
        provider: Provider::Codex,
        mode: PaneMode::Interactive,
        label: Some(private.text("new-label")),
        prompt: Some(private.text("new-prompt")),
        model: None,
        isolated_worktree: false,
        role: Some(private.text("new-role")),
        goal: Some(private.text("new-goal")),
        backstory: Some(private.text("new-backstory")),
        plan_review_mode: Default::default(),
        managed: false,
        kind: PaneKind::Terminal,
        machine_id: Some(w.here),
        request_id: Some("tab-1".to_string()),
        codex_instance: None,
    })
    .await;
    cli.next("the new tab", |frame| {
        matches!(frame, ServerToCli::AddPane { .. })
    })
    .await;
    web.send(&WebToServer::UpdatePaneRole {
        session_id: Some(session_id),
        pane_id: CODEX_TAB,
        role: Some(private.text("role")),
        goal: Some(private.text("goal")),
        backstory: Some(private.text("backstory")),
    })
    .await;
    cli.next("the role", |frame| {
        matches!(frame, ServerToCli::UpdatePaneRole { .. })
    })
    .await;
    web.send(&WebToServer::UpdatePaneLabel {
        session_id: Some(session_id),
        pane_id: CODEX_TAB,
        label: private.text("label"),
    })
    .await;
    web.send(&WebToServer::StartBot {
        session_id: Some(session_id),
        pane_id: AGENT,
        prompt: Some(private.text("bot-prompt")),
        min_iteration_interval_minutes: None,
        effort: None,
    })
    .await;
    cli.send(&CliToServer::PaneAutopilotState {
        session_id,
        pane_id: OMP_TAB,
        support: AutopilotSupport::Supported,
        state: None,
        reported_at: None,
    })
    .await;
    web.next("the autopilot's state", |frame| {
        matches!(frame, ServerToWeb::PaneAutopilotState { .. })
    })
    .await;
    web.send(&WebToServer::ControlPaneAutopilot {
        session_id,
        pane_id: OMP_TAB,
        request_id: "autopilot-1".to_string(),
        action: AutopilotAction::Start {
            spec: AutopilotStartRequest {
                prompt: Some(private.text("autopilot-prompt")),
                repeat: Some(AutopilotRepeat::AfterEachTurn),
                iteration_limit: Some(AutopilotLimit::None),
                time_limit: Some(AutopilotLimit::None),
                end_without_tool_call: None,
            },
        },
    })
    .await;
    cli.next("the autopilot's start", |frame| {
        matches!(frame, ServerToCli::ControlPaneAutopilot { .. })
    })
    .await;
    cli.send(&CliToServer::PaneAutopilotReceipt {
        session_id,
        pane_id: OMP_TAB,
        request_id: "autopilot-1".to_string(),
        outcome: AutopilotReceiptOutcome::Refused,
        reason: Some(private.text("autopilot-reason")),
    })
    .await;
    cli.send(&CliToServer::ProjectAutopilotPrompts {
        session_id,
        prompts: vec![SavedAutopilotPrompt {
            name: private.text("saved-prompt-name"),
            prompt: private.text("saved-prompt"),
            updated_at: "2026-12-29T10:00:00Z".to_string(),
        }],
        default: None,
        unreadable: false,
    })
    .await;
    web.next("the saved prompts", |frame| {
        matches!(frame, ServerToWeb::ProjectAutopilotPrompts { prompts, .. }
            if !prompts.is_empty())
    })
    .await;
    web.send(&WebToServer::UpdateAutopilotPrompts {
        session_id,
        request_id: "prompts-1".to_string(),
        change: AutopilotPromptChange::Save {
            name: private.text("kept-prompt-name"),
            prompt: private.text("kept-prompt"),
            replace: false,
        },
    })
    .await;
    cli.next("the prompt to save", |frame| {
        matches!(frame, ServerToCli::UpdateAutopilotPrompts { .. })
    })
    .await;
    cli.send(&CliToServer::AutopilotPromptsReceipt {
        session_id,
        request_id: "prompts-1".to_string(),
        outcome: AutopilotReceiptOutcome::Refused,
        reason: Some(private.text("saved-prompt-reason")),
    })
    .await;
    let task_id = Uuid::new_v4();
    w.http(
        &owner_token,
        Method::POST,
        "/projects/tasks",
        serde_json::json!({
            "task_id": task_id,
            "project_id": w.project,
            "machine_id": w.here,
            "provider": "codex",
            "prompt": private.text("task-prompt"),
        }),
    )
    .await;
    let ServerToCli::AddPane { pane_config, .. } = cli
        .next("the task", |frame| {
            matches!(frame, ServerToCli::AddPane { .. })
        })
        .await
    else {
        unreachable!()
    };
    cli.send(&CliToServer::PaneTaskUpdate {
        session_id,
        pane_id: pane_config.pane_id,
        update: Box::new(PaneTaskUpdate::failed(
            task_id,
            1,
            private.text("task-error"),
        )),
    })
    .await;

    // A work summary: the tab's conversation goes out, a summary comes back.
    web.send(&WebToServer::ListPaneWorkSummaries {
        session_id,
        pane_id: AGENT,
        include_current: true,
    })
    .await;
    let ServerToCli::GeneratePaneWorkSummary { job } = cli
        .next("the summary job", |frame| {
            matches!(frame, ServerToCli::GeneratePaneWorkSummary { .. })
        })
        .await
    else {
        unreachable!()
    };
    assert!(job.content.contains(&typed), "{}", job.content);
    let note = private.text("work-summary");
    cli.send(&CliToServer::PaneWorkSummaryResult {
        result: PaneWorkSummaryGenerationResult {
            protocol_version: job.protocol_version,
            job_id: job.job_id,
            session_id,
            pane_id: AGENT,
            window_start: job.window_start,
            source_digest: job.source_digest.clone(),
            stage: job.stage,
            chunk_index: job.chunk_index,
            kind: PaneWorkSummaryResultKind::Success,
            output: Some(match job.stage {
                PaneWorkSummaryStage::Notes => note,
                PaneWorkSummaryStage::Final => {
                    let words = [note.as_str(); 60].join(" ");
                    serde_json::json!({ "summary": words }).to_string()
                }
            }),
            error: Some(private.text("summary-error")),
            provider: Some("codex".to_string()),
            model: None,
        },
    })
    .await;

    // A key for the machine, and a repository address with a login in it.
    web.send(&WebToServer::SetMachineDeepseekConfig {
        machine_id: w.here,
        api_base_url: None,
        api_key: Some(private.text("api-key")),
        clear_api_key: false,
    })
    .await;
    daemon
        .next("the key", |frame| {
            matches!(frame, ServerToDaemon::SetDeepseekConfig { .. })
        })
        .await;
    let remote = format!(
        "https://person:{}@github.com/owner/repository",
        private.text("repository-password")
    );
    let mut other_daemon = w.daemon_elsewhere().await;
    for (host, machine_id, join_project_id) in [
        (&mut daemon, w.here, None),
        (&mut other_daemon, w.elsewhere, Some(w.project)),
    ] {
        web.send(&WebToServer::CreateProjectInstance {
            machine_id,
            cluster_owner_user_id: None,
            git_remote: remote.clone(),
            instance_name: "repository".to_string(),
            branch: "work".to_string(),
            clone_url: Some(remote.clone()),
            base_path: None,
            request_id: Some("clone".to_string()),
            join_project_id,
        })
        .await;
        host.next("the clone", |frame| {
            matches!(frame, ServerToDaemon::CreateProjectInstance { .. })
        })
        .await;
    }

    // Signing in, resetting a password and sharing.
    let (_, device) = w
        .http_answer(&owner_token, Method::POST, "/auth/device-code", json("{}"))
        .await;
    let code = json(&device)["code"].as_str().unwrap().to_string();
    private.keep("device-code", &code);
    let poll = serde_json::json!({ "code": code });
    for path in ["/auth/device-poll", "/auth/device-complete"] {
        let mut body = poll.clone();
        body["user_id"] = w.owner.to_string().into();
        w.http(&owner_token, Method::POST, path, body).await;
    }
    let (_, signed_in) = w
        .http_answer(&owner_token, Method::POST, "/auth/device-poll", poll)
        .await;
    private.keep(
        "device-token",
        json(&signed_in)["token"].as_str().expect("a token"),
    );
    w.http(
        &owner_token,
        Method::POST,
        "/auth/forgot-password",
        serde_json::json!({ "email": "member@apas.example" }),
    )
    .await;
    let reset = w
        .state
        .password_reset_tokens
        .iter()
        .next()
        .unwrap()
        .key()
        .clone();
    private.keep("password-reset-token", &reset);
    let password = private.text("password");
    w.http(
        &owner_token,
        Method::POST,
        "/auth/reset-password",
        serde_json::json!({ "token": reset, "password": password }),
    )
    .await;
    let (_, signed_in) = w
        .http_answer(
            &owner_token,
            Method::POST,
            "/auth/login",
            serde_json::json!({ "email": "member@apas.example", "password": password }),
        )
        .await;
    private.keep(
        "sign-in-token",
        json(&signed_in)["token"].as_str().expect("a token"),
    );
    let (_, shared) = w
        .http_answer(
            &owner_token,
            Method::POST,
            "/share/generate",
            serde_json::json!({ "session_id": session_id }),
        )
        .await;
    let code = json(&shared)["code"].as_str().unwrap().to_string();
    private.keep("share-code", &code);
    w.http(
        &w.token(member),
        Method::POST,
        "/share/redeem",
        serde_json::json!({ "code": code }),
    )
    .await;
    // Secrets in an address, and a body whose refusal quotes it.
    let link = private.text("invitation-token");
    let query = private.text("query");
    for path in [
        format!("/cluster/invitation-links/{link}?from={query}"),
        format!("/projects/by-remote?git_remote={remote}"),
    ] {
        w.http_answer(&owner_token, Method::GET, &path, json("null"))
            .await;
    }
    let (status, refusal) = w
        .http_answer(
            &owner_token,
            Method::POST,
            "/auth/mobile/login",
            serde_json::json!({
                "email": "member@apas.example",
                "password": "in the wrong field",
                "installation_id": "phone",
                "platform": private.text("misplaced-password"),
                "app_version": "1",
            }),
        )
        .await;
    assert!(status.is_client_error());
    assert!(refusal.contains("quagga-misplaced-password"), "{refusal}");

    // Frames that do not parse, where the parser's own text quotes a value.
    let unreadable = private.text("unreadable-host-frame");
    let frame = serde_json::json!({
        "type": "output",
        "session_id": session_id,
        "data": "",
        "pane_id": unreadable,
    })
    .to_string();
    let error = serde_json::from_str::<CliToServer>(&frame).unwrap_err();
    assert!(error.to_string().contains(&unreadable), "{error}");
    cli.send_text(frame).await;
    let unreadable = private.text("unreadable-browser-frame");
    let frame = serde_json::json!({
        "type": "input",
        "text": "",
        "pane_id": unreadable,
    })
    .to_string();
    let error = serde_json::from_str::<WebToServer>(&frame).unwrap_err();
    assert!(error.to_string().contains(&unreadable), "{error}");
    web.send_text(frame).await;
    cli.send(&CliToServer::Heartbeat).await;
    cli.next("the heartbeat's echo", |frame| {
        matches!(frame, ServerToCli::Heartbeat)
    })
    .await;
    web.so_far().await;

    // The same in what is stored: a message line, read back in every way, the
    // summaries and, after a restart, the tabs.
    let stored = w.root.join("sessions").join(session_id.to_string());
    let line = private.text("unreadable-message-line");
    let messages = stored.join("messages.jsonl");
    let mut history = std::fs::read_to_string(&messages).unwrap();
    history.push_str(&format!("\"{line}\"\n"));
    std::fs::write(&messages, history).unwrap();
    let long_ago = "2026-01-01T00:00:00Z";
    for (pane_id, after_created_at, pane_watermarks) in [
        (None, None, None),
        (Some(AGENT), None, None),
        (None, Some(long_ago.to_string()), None),
        (
            None,
            None,
            Some([(AGENT.to_string(), long_ago.to_string())].into()),
        ),
    ] {
        web.send(&WebToServer::GetSessionMessages {
            session_id,
            limit: None,
            before_id: None,
            pane_type: None,
            pane_id,
            after_created_at,
            pane_watermarks,
        })
        .await;
        web.next("the history", |frame| {
            matches!(frame, ServerToWeb::SessionMessages { .. })
        })
        .await;
    }
    web.attach(session_id).await;
    std::fs::write(
        stored.join("pane-work-summaries.json"),
        format!("{{\"version\":\"{}\"}}", private.text("unreadable-summary")),
    )
    .unwrap();
    web.send(&WebToServer::ListPaneWorkSummaries {
        session_id,
        pane_id: AGENT,
        include_current: false,
    })
    .await;
    web.so_far().await;
    w.state.pane_work_summaries.reconcile_all().await;

    drop((cli, daemon, other_daemon, web));
    w.restart().await;
    std::fs::write(
        stored.join("panes.json"),
        format!("[{{\"pane_id\":\"{}\"}}]", private.text("unreadable-tab")),
    )
    .unwrap();
    let _daemon = w.daemon_here().await;
    super::tabs::running(&w, w.here, HERE, CLI, vec![]).await;

    let log = log.text();
    assert_eq!(private.logged(&log), Vec::<&str>::new(), "logged");
    // What the log is for is still there.
    for line in [
        "Routing input to session",
        "Received UserInput for session",
        "Received Output for session",
        "Pane status for session",
        "PR created for pane",
        "terminal output was not valid base64",
        "Updating pane 12 role for session",
        "CreateProjectInstance: user=",
        "Generated device code",
        "Device poll request",
        "SMTP not configured",
        "Generated share code",
        "redeemed share code",
        "uri=/cluster/invitation-links/",
        "uri=/projects/tasks",
        "Failed to parse CLI message: data error",
        "Failed to parse message: data error",
        "Failed to parse message line",
        "Pane summary cache is unreadable",
        "the persisted pane roster does not parse",
    ] {
        assert!(log.contains(line), "{line} was not logged");
    }
}
