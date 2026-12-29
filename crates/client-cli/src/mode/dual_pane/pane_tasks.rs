//! Observe a CLI-submitted turn through the provider's native transcript.
//! No parsing of TUI output and no extra provider process.
use super::{PaneMetas, TerminalPanes, TerminalRuntimeHandle};
use crate::conversation::TurnRecord;
use crate::transcript::{read_terminal_transcript, TurnEnd};
use anyhow::{ensure, Context, Result};
use shared::{
    CliToServer, PaneTaskAction, PaneTaskBinding, PaneTaskControl, PaneTaskStatus as Status,
    PaneTaskUpdate, Provider, TerminalLifecycle, TASK_RESULT_LIMIT,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

#[derive(Clone)]
struct Report {
    update: PaneTaskUpdate,
    path: Option<PathBuf>,
    generation: u64,
}

#[derive(Clone, Default)]
pub(super) struct Reports {
    latest: Arc<Mutex<HashMap<u32, Report>>>,
    // A stop can arrive before the TUI has even started reading its PTY.
    // Keep the request in memory until this exact turn is observable.
    pending_stops: Arc<Mutex<HashMap<u32, PaneTaskControl>>>,
}

pub(super) fn send(
    tx: &Sender<CliToServer>,
    session_id: Uuid,
    pane_id: u32,
    update: PaneTaskUpdate,
) {
    let _ = tx.blocking_send(CliToServer::PaneTaskUpdate {
        session_id,
        pane_id,
        update: Box::new(update),
    });
}

pub(super) fn fail(
    tx: &Sender<CliToServer>,
    session: Uuid,
    pane: u32,
    binding: &PaneTaskBinding,
    error: impl Into<String>,
) {
    send(
        tx,
        session,
        pane,
        PaneTaskUpdate::failed(binding.task_id, binding.turn, error),
    );
}

pub(super) fn validate_launch(
    binding: &PaneTaskBinding,
    provider: Provider,
    prompt: Option<&str>,
) -> Result<()> {
    ensure!(
        shared::task_provider_supported(provider),
        "Unsupported task provider"
    );
    // The non-Linux Codex locator uses cwd recency, which cannot prove
    // which conversation a tab owns when several checkouts are shared.
    ensure!(
        provider != Provider::Codex || cfg!(target_os = "linux"),
        "Codex tasks require a Linux project host with process-owned transcripts"
    );
    let raw = prompt.unwrap_or_default();
    let prompt = shared::task_prompt(raw).map_err(anyhow::Error::msg)?;
    ensure!(
        raw == prompt && binding.turn == 1 && binding.after == 0 && binding.matches(&prompt),
        "The initial instruction does not match this task"
    );
    Ok(())
}

fn outcome(
    binding: &PaneTaskBinding,
    conversation_id: Uuid,
    instance_id: Uuid,
    turns: &[TurnRecord],
    end: Option<TurnEnd>,
) -> Option<PaneTaskUpdate> {
    let new = turns.get(binding.after..)?;
    // Codex can prepend harness context as user messages. Only the submitted
    // prompt opens a turn. A later unrelated user message fences its answer.
    let start = new.iter().position(|turn| {
        turn.role == "user" && turn.answer.is_none() && binding.matches(&turn.text)
    })?;
    let mut update = PaneTaskUpdate {
        task_id: binding.task_id,
        turn: binding.turn,
        conversation_id: Some(conversation_id),
        instance_id: Some(instance_id),
        cursor: turns.len(),
        status: Status::Running,
        result: None,
        error: None,
    };
    let reply = &new[start + 1..];
    if reply.iter().any(|turn| {
        turn.role == "user"
            && turn.answer.is_none()
            && !(end == Some(TurnEnd::Interrupted)
                && crate::transcript::is_interruption(&turn.text))
    }) {
        update.status = Status::Failed;
        update.error = Some("Another prompt changed this conversation".into());
    } else if end == Some(TurnEnd::Interrupted) {
        update.status = Status::Stopped;
    } else if end == Some(TurnEnd::Failed) {
        update.status = Status::Failed;
        update.error = Some("The provider reported an error. Inspect the task tab".into());
    } else if end == Some(TurnEnd::NoReply) {
        update.status = Status::Failed;
        update.error = Some("The provider ended the turn without a final reply".into());
    } else if let Some(question) = reply
        .iter()
        .rev()
        .filter_map(|turn| turn.question.as_ref())
        .find(|q| {
            !reply.iter().any(|turn| {
                turn.answer
                    .as_ref()
                    .is_some_and(|a| a.tool_use_id == q.tool_use_id)
            })
        })
    {
        update.status = Status::NeedsInput;
        let text = question.input.to_string();
        update.result = (text.len() <= TASK_RESULT_LIMIT).then_some(text);
    } else if let Some(last) = reply
        .last()
        .filter(|turn| turn.is_assistant() && turn.completes_work && turn.question.is_none())
    {
        if last.text.trim().is_empty() || last.text.len() > TASK_RESULT_LIMIT {
            update.status = Status::Failed;
            update.error =
                Some("The final reply was empty or exceeded 256 KiB. Inspect the task tab".into());
        } else {
            update.status = Status::Completed;
            update.result = Some(last.text.clone());
        }
    }
    Some(update)
}

impl Reports {
    pub(super) fn forget(&self, pane: u32) {
        self.latest.lock().unwrap().remove(&pane);
        self.pending_stops.lock().unwrap().remove(&pane);
    }

    pub(super) fn publish(
        &self,
        tx: &Sender<CliToServer>,
        session: Uuid,
        pane: u32,
        generation: u64,
        update: PaneTaskUpdate,
        path: Option<PathBuf>,
    ) {
        {
            let mut reports = self.latest.lock().unwrap();
            if reports.get(&pane).is_some_and(|last| {
                last.generation == generation && last.update == update && last.path == path
            }) {
                return;
            }
            reports.insert(
                pane,
                Report {
                    update: update.clone(),
                    path,
                    generation,
                },
            );
        }
        send(tx, session, pane, update);
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe(
        &self,
        tx: &Sender<CliToServer>,
        events: &std::sync::mpsc::Sender<super::TuiEvent>,
        session: Uuid,
        pane: u32,
        generation: u64,
        binding: &PaneTaskBinding,
        conversation: Uuid,
        instance: Uuid,
        turns: &[TurnRecord],
        end: Option<TurnEnd>,
        path: PathBuf,
    ) {
        if let Some(update) = outcome(binding, conversation, instance, turns, end) {
            let finished = update.status.finished();
            self.publish(tx, session, pane, generation, update, Some(path));
            let mut pending = self.pending_stops.lock().unwrap();
            if pending.get(&pane).is_some_and(|stop| {
                stop.task_id == binding.task_id
                    && stop.turn == binding.turn
                    && stop.instance_id == Some(instance)
                    && stop.conversation_id.is_none_or(|id| id == conversation)
            }) {
                let mut control = pending.remove(&pane).unwrap();
                if !finished {
                    control.conversation_id = Some(conversation);
                    // Serialize with close/reboot and repeat all live identity
                    // checks before writing the first and only interrupt.
                    let _ = events.send(super::TuiEvent::ControlPaneTask {
                        pane_id: pane,
                        control: Box::new(control),
                    });
                }
            }
        }
    }

    /// Re-read the exact file the watcher identified. A new manual turn may
    /// have started since the last poll. Its text can never authorize input.
    #[allow(clippy::too_many_arguments)]
    fn verify_turn(
        &self,
        session: Uuid,
        pane: u32,
        binding: &PaneTaskBinding,
        provider: Provider,
        runtime: &TerminalRuntimeHandle,
        conversation: Uuid,
        cwd: &Path,
    ) -> Result<Option<PaneTaskUpdate>> {
        let Some(previous) = self.latest.lock().unwrap().get(&pane).cloned() else {
            return Ok(None);
        };
        if previous.update.task_id != binding.task_id || previous.update.turn != binding.turn {
            return Ok(None);
        }
        ensure!(
            previous.update.instance_id == Some(runtime.instance_id())
                && previous.update.conversation_id == Some(conversation),
            "Task terminal or conversation changed"
        );
        let path = previous
            .path
            .context("The task has no verified transcript")?;
        let same = match provider {
            Provider::Codex => {
                verify_codex_source(cwd, runtime, &path)?;
                crate::transcript::codex_rollout_session_id(&path) == Some(conversation)
            }
            Provider::Claude => {
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    == Some(conversation)
                    && crate::claude_session_hook::reported_transcript(session, pane)
                        .is_none_or(|current| current == path)
            }
            _ => false,
        };
        ensure!(same, "Provider switched conversations");
        let current = read_terminal_transcript(&path, pane, provider == Provider::Codex)?;
        let update = outcome(
            binding,
            conversation,
            runtime.instance_id(),
            &current.turns,
            current.end,
        )
        .context("Task prompt no longer in the verified conversation")?;
        ensure!(
            current.working != Some(true) || !update.status.finished(),
            "A newer turn has started in this conversation"
        );
        Ok(Some(update))
    }

    /// Called on the same serialized event queue as add/close. Writes use
    /// the checked handle, never a second lookup by a reusable numeric ID.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn control(
        &self,
        store: &super::ProjectStore,
        pane: u32,
        command: &PaneTaskControl,
        metas: &PaneMetas,
        sessions: &Arc<Mutex<HashMap<u32, Uuid>>>,
        terminals: &TerminalPanes,
        tx: &Sender<CliToServer>,
        announce: impl FnOnce(),
    ) -> Result<()> {
        let session = store.project_id;
        let (provider, binding, cwd) = {
            let metas = metas.lock().unwrap();
            let meta = metas.get(&pane).context("Task tab has closed")?;
            ensure!(
                meta.kind.is_terminal()
                    && meta.mode == shared::PaneMode::Interactive
                    && shared::task_provider_supported(meta.provider),
                "The task tab changed provider"
            );
            (
                meta.provider,
                meta.cli_task.clone().context("Not a task tab")?,
                super::terminal_transcript_cwd(&store.dir, meta.worktree_path.as_deref()),
            )
        };
        let conversation = sessions
            .lock()
            .unwrap()
            .get(&pane)
            .copied()
            .context("Missing conversation")?;
        let runtime = terminals
            .lock()
            .unwrap()
            .get(&pane)
            .cloned()
            .context("Missing task terminal")?;
        ensure!(
            binding.task_id == command.task_id
                && command
                    .instance_id
                    .is_none_or(|id| id == runtime.instance_id())
                && command.conversation_id.is_none_or(|id| id == conversation)
                && runtime.lifecycle() == TerminalLifecycle::Running
                && !runtime.shutdown_requested(),
            "The task terminal or conversation changed"
        );
        let current = self.verify_turn(
            session,
            pane,
            &binding,
            provider,
            &runtime,
            conversation,
            &cwd,
        )?;
        match &command.action {
            PaneTaskAction::Stop => {
                ensure!(binding.turn == command.turn, "Task turn changed");
                match current {
                    Some(update) if update.status.finished() => send(tx, session, pane, update),
                    // Both provider TUIs advertise Escape as their interrupt.
                    Some(_) => runtime
                        .write_bytes(b"\x1b")
                        .context("Interrupt task turn")?,
                    None => {
                        let mut pending = command.clone();
                        pending.instance_id = Some(runtime.instance_id());
                        self.pending_stops.lock().unwrap().insert(pane, pending);
                    }
                }
                Ok(())
            }
            PaneTaskAction::Resume { prompt, after } => {
                ensure!(
                    command.instance_id.is_some()
                        && command.conversation_id.is_some()
                        && binding.turn.checked_add(1) == Some(command.turn),
                    "Stale task follow-up"
                );
                let current = current.context("The project host has not verified this turn yet")?;
                ensure!(
                    matches!(current.status, Status::Completed | Status::Stopped)
                        && current.cursor == *after,
                    "The previous turn is no longer current"
                );
                let prompt = shared::task_prompt(prompt).map_err(anyhow::Error::msg)?;
                {
                    let mut metas = metas.lock().unwrap();
                    let meta = metas.get_mut(&pane).context("Task tab closed")?;
                    ensure!(
                        meta.cli_task.as_ref() == Some(&binding)
                            && sessions.lock().unwrap().get(&pane) == Some(&conversation),
                        "Task conversation changed while preparing input"
                    );
                    meta.cli_task = Some(Box::new(PaneTaskBinding::new(
                        command.task_id,
                        command.turn,
                        *after,
                        &prompt,
                    )));
                }
                // Queue the new roster before any transcript can report a
                // response to this prompt, even on a very fast local model.
                announce();
                // Same bracketed-paste protocol and separate Enter as the web
                // conversation composer. No bytes go to any replacement PTY.
                let text = format!("\x1b[200~{prompt}\x1b[201~");
                runtime
                    .write_bytes(text.as_bytes())
                    .context("Write follow-up prompt")?;
                std::thread::sleep(std::time::Duration::from_millis(
                    shared::TERMINAL_SUBMIT_SETTLE_MS,
                ));
                ensure!(
                    !runtime.shutdown_requested(),
                    "Terminal closed before submitting the prompt"
                );
                runtime
                    .write_bytes(b"\r")
                    .context("Submit follow-up prompt")?;
                Ok(())
            }
        }
    }
}

/// The previous file can still exist after an in-TUI conversation switch.
/// Resolve ownership again just before writing to the terminal.
#[cfg(target_os = "linux")]
fn verify_codex_source(cwd: &Path, runtime: &TerminalRuntimeHandle, path: &Path) -> Result<()> {
    // A task's tab never runs on a Codex instance.
    let home = crate::transcript::CodexHome::default_login()
        .context("No home directory for Codex transcript lookup")?;
    let group = runtime
        .process_group_id()
        .context("The task has no provider process group")?;
    let current = match crate::transcript::find_codex_rollout_for_process_group(&home, cwd, group) {
        Some(owned) => Some(owned),
        None => crate::transcript::codex_daemon::find_rollouts(
            &home,
            &HashMap::from([(group, cwd.to_owned())]),
        )?
        .remove(&group),
    };
    ensure!(
        current.as_deref() == Some(path),
        "Cannot confirm that Codex still owns this conversation"
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn verify_codex_source(_: &Path, _: &TerminalRuntimeHandle, _: &Path) -> Result<()> {
    anyhow::bail!("Codex tasks require a Linux project host with process-owned transcripts")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{parse_claude, parse_codex};

    fn check(
        binding: &PaneTaskBinding,
        turns: &[TurnRecord],
        end: Option<TurnEnd>,
    ) -> Option<PaneTaskUpdate> {
        outcome(
            binding,
            Uuid::from_u128(10),
            Uuid::from_u128(20),
            turns,
            end,
        )
    }

    #[test]
    fn a_completion_can_arrive_after_the_text_without_advancing_the_cursor() {
        let id = Uuid::new_v4();
        let first = PaneTaskBinding::new(id, 1, 0, "Build this");
        let partial = r#"
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"harness context"}]}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"text":"Build this"}]}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"Done"}]}}
"#;
        let turns = parse_codex(partial);
        let pending = check(&first, &turns, None).unwrap();
        assert_eq!(pending.status, Status::Running);
        assert!(pending.result.is_none());
        let turns = parse_codex(&format!(
            r#"{partial}
{{"type":"event_msg","payload":{{"type":"task_complete"}}}}"#
        ));
        let done = check(&first, &turns, None).unwrap();
        assert_eq!(done.status, Status::Completed);
        assert_eq!(done.cursor, pending.cursor);
        assert_eq!(done.result.as_deref(), Some("Done"));

        let next = PaneTaskBinding::new(id, 2, done.cursor, "Build this");
        assert!(check(&next, &turns, None).is_none());
        let repeated = [turns.clone(), turns].concat();
        let second = check(&next, &repeated, None).unwrap();
        assert_eq!(second.turn, 2);
        assert_eq!(second.cursor, done.cursor * 2);
        assert_eq!(second.status, Status::Completed);
    }

    #[test]
    fn another_prompt_or_an_interruption_cannot_supply_the_answer() {
        let task = PaneTaskBinding::new(Uuid::new_v4(), 1, 0, "Inspect");
        let other = parse_claude(
            r#"
{"type":"user","message":{"content":"Another request"}}
{"type":"assistant","message":{"content":"Wrong answer","stop_reason":"end_turn"}}
"#,
        );
        assert!(check(&task, &other, None).is_none());
        let mut turns = parse_claude(
            r#"
{"type":"user","message":{"content":"Inspect"}}
{"type":"assistant","message":{"content":"Checking","stop_reason":"tool_use"}}
"#,
        );
        let failed = check(&task, &turns, Some(TurnEnd::Failed)).unwrap();
        assert_eq!(failed.status, Status::Failed);
        assert!(failed.result.is_none());
        let mut interrupted = turns.clone();
        interrupted.extend(parse_claude(
            r#"{"type":"user","message":{"content":"[Request interrupted by user]"}}"#,
        ));
        assert_eq!(
            check(&task, &interrupted, Some(TurnEnd::Interrupted))
                .unwrap()
                .status,
            Status::Stopped
        );
        turns.extend(other);
        for end in [None, Some(TurnEnd::Interrupted)] {
            let changed = check(&task, &turns, end).unwrap();
            assert_eq!(changed.status, Status::Failed);
            assert!(changed.result.is_none());
        }
    }

    #[test]
    fn a_question_waits_for_its_answer_before_returning_a_result() {
        let task = PaneTaskBinding::new(Uuid::new_v4(), 1, 0, "Choose");
        let question = r#"
{"type":"user","message":{"content":"Choose"}}
{"type":"assistant","message":{"content":[{"type":"tool_use","id":"q","name":"AskUserQuestion","input":{"questions":[{"question":"Which option?"}]}}],"stop_reason":"tool_use"}}
"#;
        let reply = check(&task, &parse_claude(question), None).unwrap();
        assert_eq!(reply.status, Status::NeedsInput);
        assert!(reply.result.unwrap().contains("Which option?"));
        let answered = question.to_owned()
            + r#"
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"q","content":"First option"}]}}
{"type":"assistant","message":{"content":"Option 1","stop_reason":"end_turn"}}
"#;
        let reply = check(&task, &parse_claude(&answered), None).unwrap();
        assert_eq!(reply.status, Status::Completed);
        assert_eq!(reply.result.as_deref(), Some("Option 1"));
    }

    #[test]
    fn only_a_new_supported_terminal_can_start_a_bound_prompt() {
        let mut binding = PaneTaskBinding::new(Uuid::new_v4(), 1, 0, "Build");
        assert!(validate_launch(&binding, Provider::Claude, Some("Build")).is_ok());
        assert!(validate_launch(&binding, Provider::Omp, Some("Build")).is_err());
        assert!(validate_launch(&binding, Provider::Claude, Some("Other")).is_err());
        assert!(validate_launch(&binding, Provider::Claude, None).is_err());
        binding.turn += 1;
        assert!(validate_launch(&binding, Provider::Claude, Some("Build")).is_err());
    }

    #[test]
    fn an_early_interrupt_waits_for_its_prompt_and_its_pty_and_is_sent_once() {
        let reports = Reports::default();
        let binding = PaneTaskBinding::new(Uuid::new_v4(), 1, 0, "Wait");
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let (events, received) = std::sync::mpsc::channel();
        let session = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        let instance = Uuid::new_v4();
        reports.pending_stops.lock().unwrap().insert(
            7,
            PaneTaskControl {
                task_id: binding.task_id,
                turn: 1,
                instance_id: Some(instance),
                conversation_id: None,
                action: PaneTaskAction::Stop,
            },
        );
        let turns = parse_claude(r#"{"type":"user","message":{"content":"Wait"}}"#);
        let report = |pty, turns: &[TurnRecord]| {
            reports.observe(
                &tx,
                &events,
                session,
                7,
                0,
                &binding,
                conversation,
                pty,
                turns,
                None,
                PathBuf::from("transcript"),
            );
        };
        report(instance, &[]);
        report(Uuid::new_v4(), &turns);
        assert!(received.try_recv().is_err());
        report(instance, &turns);
        report(instance, &turns);
        let super::super::TuiEvent::ControlPaneTask { pane_id, control } =
            received.try_recv().unwrap()
        else {
            panic!("expected a task control")
        };
        assert_eq!(pane_id, 7);
        assert_eq!(control.instance_id, Some(instance));
        assert_eq!(control.conversation_id, Some(conversation));
        assert!(matches!(control.action, PaneTaskAction::Stop));
        assert!(received.try_recv().is_err());
    }

    #[test]
    fn unchanged_observations_are_resent_on_reconnect() {
        let reports = Reports::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let update = PaneTaskUpdate::failed(Uuid::new_v4(), 1, "launch failed");
        let session = Uuid::new_v4();
        for generation in [0, 0, 1, 1] {
            reports.publish(&tx, session, 7, generation, update.clone(), None);
        }
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
    }
}
