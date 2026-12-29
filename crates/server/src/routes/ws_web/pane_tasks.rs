//! HTTP entry points for scripts. They use the same instance authorization,
//! terminal policy, pane allocation and roster as the web socket.
use super::{instance_runtime_access, new_pane_launch_refusal, InstanceTarget, NewPaneSpec};
use crate::{
    db::pane_tasks::TaskRecord,
    error::AppError,
    routes::{auth::require_active_claims, mobile_auth::claims_from_headers},
    session::{InstanceAttachment, SessionManager},
    state::AppState,
};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use shared::{
    PaneKind, PaneMode, PaneTask, PaneTaskAction, PaneTaskBinding, PaneTaskControl,
    PaneTaskStatus as Status, PaneTaskUpdate, ResumePaneTask, RunPaneTask, ServerToCli,
    TerminalLifecycle, PANE_TASK_CAPABILITY, TASK_RESULT_LIMIT,
};
use uuid::Uuid;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route("/projects/tasks", post(run))
        .route("/projects/tasks/:id", get(status))
        .route("/projects/tasks/:id/resume", post(resume))
        .route("/projects/tasks/:id/stop", post(stop))
}

type Response = Result<Json<PaneTask>, AppError>;

async fn actor(state: &AppState, headers: &HeaderMap) -> Result<Uuid, AppError> {
    let claims = claims_from_headers(headers, state)?;
    // A device token belongs to the mobile mutation API and its feature gates.
    if claims.device_session_id.is_some() {
        return Err(AppError::Forbidden(
            "Use an APAS CLI login for task commands".into(),
        ));
    }
    let user = require_active_claims(state, &claims).await?;
    Uuid::parse_str(&user.id).map_err(|_| AppError::AuthError("Invalid account ID".into()))
}

fn unavailable() -> AppError {
    AppError::Conflict("The project is not running on the selected machine. Open it in APAS and check the machine ID".into())
}

async fn target(
    state: &AppState,
    session_id: Uuid,
    machine_id: Option<Uuid>,
    user: Uuid,
) -> Result<InstanceAttachment, AppError> {
    let instance = match machine_id {
        Some(id) => state.sessions.instance_on_machine(&session_id, &id),
        None => {
            let mut instances = state.sessions.session_attachments(&session_id);
            if instances.len() > 1 {
                return Err(AppError::Conflict(
                    "Several machines run this project. Specify --machine <UUID>".into(),
                ));
            }
            instances.pop()
        }
    }
    .ok_or_else(unavailable)?;
    if !instance_runtime_access(state, &session_id, &user, &instance).await {
        return Err(AppError::Forbidden(
            "Project runtime access required on this machine".into(),
        ));
    }
    if !state
        .sessions
        .cli_supports_capability(&instance.cli_id, PANE_TASK_CAPABILITY)
    {
        return Err(AppError::Conflict(
            "Update and reconnect the project host to use CLI tasks".into(),
        ));
    }
    Ok(instance)
}

async fn run(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<RunPaneTask>,
) -> Response {
    let actor = actor(&state, &headers).await?;
    if !shared::task_provider_supported(request.provider) || request.task_id.is_nil() {
        return Err(AppError::BadRequest(
            "Use a new task UUID and a supported task provider (codex or claude)".into(),
        ));
    }
    let prompt =
        shared::task_prompt(&request.prompt).map_err(|s| AppError::BadRequest(s.into()))?;
    let project = request.project_id.to_string();
    if !state
        .db
        .has_project_content_access(&project, &actor.to_string())
        .await?
    {
        return Err(AppError::Forbidden("Project access required".into()));
    }
    // Match SessionStart and project close: take the open-state lock before
    // the lifecycle permit and keep it until the launch has been queued.
    let _open = state.sessions.project_open_state_guard(&project).await;
    let session_id = state
        .sessions
        .active_session_for_project(&project)
        .ok_or_else(unavailable)?;
    let (actual, _guard) = state
        .active_session_operation(&session_id.to_string())
        .await
        .map_err(|_| unavailable())?;
    if project != actual || crate::open_state::is_recorded_closed(&state, &project).await {
        return Err(unavailable());
    }
    let host = target(&state, session_id, request.machine_id, actor).await?;
    let target = host
        .machine_id
        .map(InstanceTarget::Machine)
        .unwrap_or(InstanceTarget::Primary);
    new_pane_launch_refusal(
        &state,
        &session_id,
        PaneKind::Terminal,
        request.provider,
        None,
        true,
        Some(target),
    )
    .await
    .map_err(AppError::Forbidden)?;

    let tag = host.machine_id.filter(|_| host.capable);
    let pane_id = state
        .sessions
        .allocate_pane_id(&session_id, tag)
        .ok_or_else(|| AppError::Conflict("The project has no free tab IDs".into()))?;
    let spec = NewPaneSpec {
        provider: request.provider,
        mode: PaneMode::Interactive,
        kind: PaneKind::Terminal,
        label: Some(format!(
            "{:?} task {}",
            request.provider,
            &request.task_id.to_string()[..8]
        )),
        prompt: None,
        model: None,
        isolated_worktree: false,
        role: None,
        goal: None,
        backstory: None,
        plan_review_mode: Default::default(),
        managed: false,
        codex_instance: None,
    };
    let mut pane_config = spec.pane_config(pane_id, tag, host.hostname.clone());
    let binding = PaneTaskBinding::new(request.task_id, 1, 0, &prompt);
    pane_config.cli_task = Some(Box::new(binding.clone()));
    let record = TaskRecord {
        actor,
        task: PaneTask {
            task_id: request.task_id,
            project_id: request.project_id,
            session_id,
            pane_id,
            machine_id: host.machine_id,
            provider: request.provider,
            turn: 1,
            status: Status::Starting,
            result: None,
            error: None,
        },
        binding,
        // Codex replaces the provisional pane UUID with its own thread ID.
        conversation_id: None,
        instance_id: None,
        cursor: 0,
        submitted_at: chrono::Utc::now(),
        revision: 0,
    };
    let created = state.db.create_pane_task(&record).await;
    if !matches!(created, Ok(true)) {
        state.sessions.release_pane_id(&session_id, pane_id);
        created?;
        return Err(AppError::Conflict(
            "Task ID already in use. Check its status".into(),
        ));
    }

    let message = ServerToCli::AddPane {
        session_id,
        pane_config,
        isolated_worktree: false,
        initial_input: Some(prompt),
    };
    if !dispatch(&state, &host, session_id, message).await {
        state.sessions.release_pane_id(&session_id, pane_id);
        let mut failed = record;
        failed.task.status = Status::Failed;
        failed.task.error = Some("The project host disconnected before delivery".into());
        state.db.replace_pane_task(&mut failed).await?;
        return Err(unavailable());
    }
    Ok(Json(record.task))
}

/// Pin the exact authorized connection, even if the primary changes while
/// the database write is in progress. Never redirect to a replacement CLI.
async fn dispatch(
    state: &AppState,
    host: &InstanceAttachment,
    session: Uuid,
    message: ServerToCli,
) -> bool {
    state
        .sessions
        .instance_for_cli(&session, &host.cli_id)
        .as_ref()
        == Some(host)
        && state.sessions.send_to_cli(&host.cli_id, message).await
}

async fn load(state: &AppState, id: Uuid, actor: Uuid) -> Result<TaskRecord, AppError> {
    let record = state
        .db
        .pane_task(id)
        .await?
        .filter(|record| record.actor == actor)
        .ok_or_else(|| AppError::NotFound("Task not found for this account".into()))?;
    let task = &record.task;
    let machine = task.machine_id.map(|id| id.to_string());
    if !state
        .db
        .check_session_runtime_access(
            &task.session_id.to_string(),
            &actor.to_string(),
            machine.as_deref(),
        )
        .await?
    {
        return Err(AppError::Forbidden(
            "Project runtime access required".into(),
        ));
    }
    Ok(record)
}

fn matches_pane(record: &TaskRecord, pane: &shared::PaneConfig) -> bool {
    pane.pane_id == record.task.pane_id
        && pane.cli_task.as_deref() == Some(&record.binding)
        && pane.provider == record.task.provider
        && pane.mode == PaneMode::Interactive
        && pane.kind == PaneKind::Terminal
        && pane
            .machine_id
            .is_none_or(|id| Some(id) == record.task.machine_id)
        && record
            .conversation_id
            .is_none_or(|id| id == pane.session_id)
}

fn check_roster(sessions: &SessionManager, record: &TaskRecord) -> Result<(), AppError> {
    let task = &record.task;
    let pane = sessions
        .get_session_panes(&task.session_id)
        .into_iter()
        .find(|p| p.pane_id == task.pane_id);
    if !pane.as_ref().is_some_and(|p| matches_pane(record, p)) {
        return Err(AppError::Conflict(
            "The task tab or its conversation has changed".into(),
        ));
    }
    Ok(())
}

async fn check_terminal(sessions: &SessionManager, record: &TaskRecord) -> Result<(), AppError> {
    check_roster(sessions, record)?;
    let task = &record.task;
    // On reconnect the host announces its roster before it sends the PTY
    // snapshots. Allow that batch to arrive. A known replacement or exit
    // is conclusive and must never wait for some other terminal to appear.
    let identity = || sessions.terminal_identity(task.session_id, task.pane_id);
    let mut terminal = identity();
    for _ in 0..20 {
        if terminal.is_some_and(|(id, lifecycle)| {
            id.is_some_and(|pty| Some(pty) != record.instance_id)
                || matches!(
                    lifecycle,
                    TerminalLifecycle::Running | TerminalLifecycle::Exited
                )
        }) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        check_roster(sessions, record)?;
        terminal = identity();
    }
    match terminal {
        Some((Some(pty), TerminalLifecycle::Running)) if record.instance_id == Some(pty) => Ok(()),
        None | Some((_, TerminalLifecycle::Unknown | TerminalLifecycle::Disconnected)) => {
            Err(AppError::Conflict(
                "Waiting for the host to confirm the terminal. Check its status again".into(),
            ))
        }
        _ => Err(AppError::Conflict(
            "The task terminal is no longer running or has been replaced".into(),
        )),
    }
}

/// An interrupt during provider startup can exit the entire PTY without
/// producing a transcript. Only a positive exit of this tab can confirm it.
fn terminal_exit(state: &AppState, record: &TaskRecord) -> Option<PaneTaskUpdate> {
    let task = &record.task;
    let (Some(pty), TerminalLifecycle::Exited) = state
        .sessions
        .terminal_identity(task.session_id, task.pane_id)?
    else {
        return None;
    };
    if record.instance_id.is_some_and(|id| id != pty)
        || check_roster(&state.sessions, record).is_err()
    {
        return None;
    }
    let mut update = PaneTaskUpdate::failed(
        task.task_id,
        task.turn,
        "The terminal exited before confirming a final reply",
    );
    update.instance_id = Some(pty);
    if task.status == Status::Stopping {
        update.status = Status::Stopped;
        update.error = None;
    }
    Some(update)
}

async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let actor = actor(&state, &headers).await?;
    let mut record = load(&state, id, actor).await?;
    if !record.task.status.finished() {
        // A transient disconnect must never turn idle into a successful result.
        target(
            &state,
            record.task.session_id,
            record.task.machine_id,
            actor,
        )
        .await?;
        if let Some(exit) = terminal_exit(&state, &record) {
            if apply_update(&mut record, &exit) && !state.db.replace_pane_task(&mut record).await? {
                return Ok(Json(load(&state, id, actor).await?.task));
            }
        } else if record.task.status == Status::Stopping
            && chrono::Utc::now() - record.submitted_at > chrono::Duration::seconds(30)
        {
            return Err(AppError::Conflict(
                "The provider has not confirmed the interruption. Inspect the task tab".into(),
            ));
        } else if record.cursor > record.binding.after {
            // Until this prompt is acknowledged the host can still be
            // announcing its new binding, including during an immediate stop.
            check_terminal(&state.sessions, &record).await?;
        } else if chrono::Utc::now() - record.submitted_at > chrono::Duration::seconds(90) {
            return Err(AppError::Conflict(
                "The provider has not confirmed this turn. Inspect its tab before retrying".into(),
            ));
        }
    }
    Ok(Json(record.task))
}

async fn resume(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(request): Json<ResumePaneTask>,
) -> Response {
    let prompt =
        shared::task_prompt(&request.prompt).map_err(|s| AppError::BadRequest(s.into()))?;
    control(state, headers, id, Some(prompt)).await
}

async fn stop(State(state): State<AppState>, headers: HeaderMap, Path(id): Path<Uuid>) -> Response {
    control(state, headers, id, None).await
}

async fn control(
    state: AppState,
    headers: HeaderMap,
    id: Uuid,
    prompt: Option<String>,
) -> Response {
    let actor = actor(&state, &headers).await?;
    let previous = load(&state, id, actor).await?;
    if prompt.is_none()
        && (previous.task.status.finished() || previous.task.status == Status::Stopping)
    {
        return Ok(Json(previous.task));
    }
    let project = previous.task.project_id.to_string();
    let session = previous.task.session_id;
    // Keep dispatch in the same order as the durable transitions, including
    // a stop submitted while a resume is on its way to the host.
    let _open = state.sessions.project_open_state_guard(&project).await;
    let (actual, _guard) = state
        .active_session_operation(&session.to_string())
        .await
        .map_err(|_| unavailable())?;
    if actual != project || crate::open_state::is_recorded_closed(&state, &project).await {
        return Err(unavailable());
    }
    let mut record = previous.clone();
    let host = target(&state, session, record.task.machine_id, actor).await?;
    if host.machine_id != record.task.machine_id {
        return Err(unavailable());
    }
    let action = if let Some(prompt) = prompt {
        if !matches!(record.task.status, Status::Completed | Status::Stopped)
            || record.conversation_id.is_none()
            || record.cursor == 0
        {
            return Err(AppError::Conflict(
                "Resume requires a completed or interrupted turn in a live conversation".into(),
            ));
        }
        check_terminal(&state.sessions, &record).await?;
        let turn = record
            .task
            .turn
            .checked_add(1)
            .ok_or_else(|| AppError::Conflict("Turn limit reached".into()))?;
        record.task.turn = turn;
        record.binding = PaneTaskBinding::new(id, turn, record.cursor, &prompt);
        record.task.status = Status::Starting;
        record.task.result = None;
        record.task.error = None;
        record.submitted_at = chrono::Utc::now();
        PaneTaskAction::Resume {
            prompt,
            after: record.cursor,
        }
    } else {
        // Stop can be queued immediately after run, before the first roster.
        // The host checks the task binding even for that early request.
        if record.task.status != Status::Starting {
            check_terminal(&state.sessions, &record).await?;
        }
        record.task.status = Status::Stopping;
        record.task.result = None;
        record.submitted_at = chrono::Utc::now();
        PaneTaskAction::Stop
    };
    if !state.db.replace_pane_task(&mut record).await? {
        return Err(AppError::Conflict(
            "The task changed concurrently. Check its status".into(),
        ));
    }
    let message = ServerToCli::ControlPaneTask {
        session_id: session,
        pane_id: record.task.pane_id,
        control: Box::new(PaneTaskControl {
            task_id: id,
            turn: record.task.turn,
            instance_id: record.instance_id,
            conversation_id: record.conversation_id,
            action,
        }),
    };
    if !dispatch(&state, &host, session, message).await {
        // The channel never accepted the command. Preserve the last answer
        // unless a newer observation has already advanced this task.
        let mut restore = TaskRecord {
            revision: record.revision,
            ..previous
        };
        state.db.replace_pane_task(&mut restore).await?;
        return Err(unavailable());
    }
    Ok(Json(record.task))
}

/// Only the instance that received this turn can advance it. Replayed and
/// late reports cannot overwrite a terminal outcome or the next turn.
pub(crate) async fn observe(
    state: &AppState,
    cli: Uuid,
    session: Uuid,
    pane_id: u32,
    update: PaneTaskUpdate,
) -> anyhow::Result<()> {
    let Some(host) = state.sessions.instance_for_cli(&session, &cli) else {
        return Ok(());
    };
    if !state
        .sessions
        .cli_supports_capability(&cli, PANE_TASK_CAPABILITY)
    {
        return Ok(());
    }
    let Ok((project, _guard)) = state.active_session_operation(&session.to_string()).await else {
        return Ok(());
    };
    // A stop and the final reply may cross on the wire. Re-read after a
    // lost compare-and-swap, without resending either command.
    loop {
        let Some(mut record) = state.db.pane_task(update.task_id).await? else {
            return Ok(());
        };
        let task = &record.task;
        if task.project_id.to_string() != project
            || task.session_id != session
            || task.pane_id != pane_id
            || task.machine_id != host.machine_id
            || task.turn != update.turn
            || task.status.finished()
        {
            return Ok(());
        }
        // Spawn failures can precede or prevent the first roster. Successful
        // replies require the actual tab, transcript and process identity.
        if update.status != Status::Failed {
            let Some(pane) = state
                .sessions
                .get_session_panes(&session)
                .into_iter()
                .find(|p| p.pane_id == pane_id)
            else {
                return Ok(());
            };
            if !matches_pane(&record, &pane)
                || update
                    .conversation_id
                    .is_some_and(|id| id != pane.session_id)
                || update.instance_id.is_none()
                || state
                    .sessions
                    .terminal_identity(session, pane_id)
                    .and_then(|(id, _)| id)
                    != update.instance_id
            {
                return Ok(());
            }
        }
        let exit = (update.status == Status::Failed && update.instance_id.is_some())
            .then(|| terminal_exit(state, &record))
            .flatten();
        if !apply_update(&mut record, exit.as_ref().unwrap_or(&update)) {
            return Ok(());
        }
        if state.db.replace_pane_task(&mut record).await? {
            return Ok(());
        }
    }
}

fn apply_update(record: &mut TaskRecord, update: &PaneTaskUpdate) -> bool {
    if record.task.task_id != update.task_id
        || record.task.turn != update.turn
        || record.task.status.finished()
        || matches!(update.status, Status::Starting | Status::Stopping)
        || record
            .conversation_id
            .zip(update.conversation_id)
            .is_some_and(|(a, b)| a != b)
        || record
            .instance_id
            .zip(update.instance_id)
            .is_some_and(|(a, b)| a != b)
        || (record.task.status == Status::Stopping && !update.status.finished())
    {
        return false;
    }
    if !matches!(update.status, Status::Failed | Status::Stopped)
        && (update.cursor <= record.binding.after
            || update.cursor < record.cursor
            || update.instance_id.is_none()
            || update.conversation_id.is_none())
    {
        return false;
    }
    if update.status == Status::Completed
        && !update
            .result
            .as_ref()
            .is_some_and(|text| !text.trim().is_empty() && text.len() <= TASK_RESULT_LIMIT)
    {
        return false;
    }
    let previous = record.clone();
    record.task.status = update.status;
    record.task.result = match update.status {
        Status::Completed | Status::NeedsInput => update
            .result
            .clone()
            .filter(|t| t.len() <= TASK_RESULT_LIMIT),
        _ => None,
    };
    record.task.error = (update.status == Status::Failed).then(|| {
        update
            .error
            .as_ref()
            .map(|text| text.chars().take(4096).collect())
            .unwrap_or_else(|| "The provider failed".into())
    });
    record.instance_id = update.instance_id.or(record.instance_id);
    record.conversation_id = update.conversation_id.or(record.conversation_id);
    record.cursor = update.cursor.max(record.cursor);
    *record != previous
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::Provider;

    fn fixture() -> (TaskRecord, PaneTaskUpdate) {
        let id = Uuid::new_v4();
        let project = Uuid::new_v4();
        let record = TaskRecord {
            actor: Uuid::new_v4(),
            task: PaneTask {
                task_id: id,
                project_id: project,
                session_id: project,
                pane_id: 4,
                machine_id: Some(Uuid::new_v4()),
                provider: Provider::Codex,
                turn: 2,
                status: Status::Starting,
                result: None,
                error: None,
            },
            binding: PaneTaskBinding::new(id, 2, 3, "continue"),
            conversation_id: Some(Uuid::new_v4()),
            instance_id: Some(Uuid::new_v4()),
            cursor: 3,
            submitted_at: chrono::Utc::now(),
            revision: 0,
        };
        let update = PaneTaskUpdate {
            task_id: id,
            turn: 2,
            conversation_id: record.conversation_id,
            instance_id: record.instance_id,
            cursor: 5,
            status: Status::Completed,
            result: Some("done".into()),
            error: None,
        };
        (record, update)
    }

    #[test]
    fn late_foreign_incomplete_or_oversized_results_are_ignored() {
        let (record, update) = fixture();
        for bad in [
            PaneTaskUpdate {
                task_id: Uuid::new_v4(),
                ..update.clone()
            },
            PaneTaskUpdate {
                turn: 1,
                ..update.clone()
            },
            PaneTaskUpdate {
                instance_id: Some(Uuid::new_v4()),
                ..update.clone()
            },
            PaneTaskUpdate {
                conversation_id: Some(Uuid::new_v4()),
                ..update.clone()
            },
            PaneTaskUpdate {
                instance_id: None,
                ..update.clone()
            },
            PaneTaskUpdate {
                conversation_id: None,
                ..update.clone()
            },
            PaneTaskUpdate {
                cursor: record.binding.after,
                ..update.clone()
            },
            PaneTaskUpdate {
                result: Some(" ".into()),
                ..update.clone()
            },
            PaneTaskUpdate {
                result: Some("x".repeat(TASK_RESULT_LIMIT + 1)),
                ..update.clone()
            },
        ] {
            let mut original = record.clone();
            assert!(!apply_update(&mut original, &bad));
            assert_eq!(original, record);
        }
    }

    #[test]
    fn stop_requires_evidence_and_does_not_overwrite_a_racing_completion() {
        let (mut record, done) = fixture();
        let mut running = done.clone();
        running.status = Status::Running;
        assert!(apply_update(&mut record, &running));
        assert!(record.task.result.is_none());
        assert!(!apply_update(&mut record, &running));
        record.task.status = Status::Stopping;
        assert!(!apply_update(&mut record, &running));
        assert_eq!(record.task.status, Status::Stopping);
        let mut stopped = record.clone();
        let abort = PaneTaskUpdate {
            status: Status::Stopped,
            ..done.clone()
        };
        assert!(apply_update(&mut stopped, &abort));
        assert!(stopped.task.result.is_none());
        assert!(!apply_update(&mut stopped, &done));
        assert!(apply_update(&mut record, &done));
        assert!(!apply_update(&mut record, &abort));
        assert_eq!(record.task.status, Status::Completed);
        assert_eq!(record.task.result.as_deref(), Some("done"));
    }

    fn tab(record: &TaskRecord) -> shared::PaneConfig {
        serde_json::from_value(serde_json::json!({
            "pane_id": record.task.pane_id, "session_id": record.conversation_id,
            "machine_id": record.task.machine_id, "provider": "codex", "mode": "interactive",
            "kind": "terminal", "cli_task": record.binding,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn a_reconnect_can_report_the_pty_after_the_roster_but_must_match_it() {
        let (record, _) = fixture();
        let sessions = SessionManager::new();
        let session = record.task.session_id;
        sessions.create_session(session, record.actor, Uuid::new_v4());
        sessions.set_session_panes(&session, vec![tab(&record)]);
        let announce = |id| {
            sessions
                .reconcile_terminal_state_from(
                    None,
                    &session,
                    record.task.pane_id,
                    id,
                    TerminalLifecycle::Running,
                    None,
                    None,
                )
                .unwrap();
        };
        let (result, _) = tokio::join!(check_terminal(&sessions, &record), async {
            tokio::task::yield_now().await;
            announce(record.instance_id);
        });
        result.unwrap();
        announce(Some(Uuid::new_v4()));
        assert!(check_terminal(&sessions, &record).await.is_err());
    }

    #[test]
    fn a_recycled_tab_number_is_not_the_task() {
        let (record, _) = fixture();
        let pane = tab(&record);
        assert!(matches_pane(&record, &pane));
        for stale in [
            shared::PaneConfig {
                cli_task: None,
                ..pane.clone()
            },
            shared::PaneConfig {
                provider: Provider::Claude,
                ..pane.clone()
            },
            shared::PaneConfig {
                session_id: Uuid::new_v4(),
                ..pane.clone()
            },
            shared::PaneConfig {
                machine_id: Some(Uuid::new_v4()),
                ..pane.clone()
            },
            shared::PaneConfig {
                cli_task: Some(Box::new(PaneTaskBinding::new(
                    Uuid::new_v4(),
                    1,
                    0,
                    "continue",
                ))),
                ..pane
            },
        ] {
            assert!(!matches_pane(&record, &stale));
        }
    }
}
