//! A CLI task is one turn at a time in a normal interactive terminal.
//! The project host is the only participant that can observe provider completion.

use crate::Provider;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PANE_TASK_CAPABILITY: &str = "cli_pane_tasks_v1";
pub const TASK_PROMPT_LIMIT: usize = 16_000;
pub const TASK_RESULT_LIMIT: usize = 256 * 1024;

pub fn task_provider_supported(provider: Provider) -> bool {
    matches!(provider, Provider::Codex | Provider::Claude)
}

/// A prompt crosses both an argv boundary and, on resume, a terminal paste
/// boundary. Never let it supply provider options or terminal escape sequences.
pub fn task_prompt(raw: &str) -> Result<String, &'static str> {
    let normalized = raw.replace("\r\n", "\n");
    let prompt = normalized.trim();
    if prompt.is_empty() || prompt.len() > TASK_PROMPT_LIMIT {
        return Err("Provide a prompt of 1 to 16000 bytes");
    }
    if prompt
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err("A task prompt cannot contain terminal control characters");
    }
    if prompt.starts_with(['-', '/', '!']) {
        return Err("Start the prompt with an instruction, not an option or a provider command");
    }
    Ok(prompt.to_owned())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunPaneTask {
    pub task_id: Uuid,
    pub project_id: Uuid,
    #[serde(default)]
    pub machine_id: Option<Uuid>,
    pub provider: Provider,
    pub prompt: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumePaneTask {
    pub prompt: String,
}

/// The only task metadata saved in a project's roster. The prompt is
/// identified by a namespaced UUID for equality, never used for authority.
/// `after` excludes all transcript records consumed by earlier turns, even
/// when the same instruction is submitted twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaneTaskBinding {
    pub task_id: Uuid,
    pub turn: u32,
    pub after: usize,
    pub prompt_id: Uuid,
}

impl PaneTaskBinding {
    pub fn new(task_id: Uuid, turn: u32, after: usize, prompt: &str) -> Self {
        Self {
            task_id,
            turn,
            after,
            prompt_id: Uuid::new_v5(&task_id, prompt.trim().as_bytes()),
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        Uuid::new_v5(&self.task_id, text.trim().as_bytes()) == self.prompt_id
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PaneTaskStatus {
    Starting,
    Running,
    NeedsInput,
    Stopping,
    Completed,
    Stopped,
    Failed,
}

impl PaneTaskStatus {
    pub fn finished(self) -> bool {
        matches!(self, Self::Completed | Self::Stopped | Self::Failed)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::NeedsInput => "needs_input",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }
}

/// HTTP and CLI success body. Identifiers other than task_id are for locating
/// the tab in APAS. They cannot be used in place of the task id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneTask {
    pub task_id: Uuid,
    pub project_id: Uuid,
    pub session_id: Uuid,
    pub pane_id: u32,
    pub machine_id: Option<Uuid>,
    pub provider: Provider,
    pub turn: u32,
    pub status: PaneTaskStatus,
    pub result: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PaneTaskAction {
    Resume { prompt: String, after: usize },
    Stop,
}

/// A control applies only to this particular turn in this particular PTY.
/// Stop may arrive before the host has announced the initial terminal.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PaneTaskControl {
    pub task_id: Uuid,
    pub turn: u32,
    pub conversation_id: Option<Uuid>,
    pub instance_id: Option<Uuid>,
    pub action: PaneTaskAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PaneTaskUpdate {
    pub task_id: Uuid,
    pub turn: u32,
    pub conversation_id: Option<Uuid>,
    pub instance_id: Option<Uuid>,
    pub cursor: usize,
    pub status: PaneTaskStatus,
    pub result: Option<String>,
    pub error: Option<String>,
}

impl PaneTaskUpdate {
    pub fn failed(task_id: Uuid, turn: u32, error: impl Into<String>) -> Self {
        Self {
            task_id,
            turn,
            conversation_id: None,
            instance_id: None,
            cursor: 0,
            status: PaneTaskStatus::Failed,
            result: None,
            error: Some(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_text_cannot_be_options_or_terminal_input() {
        for input in [
            " ",
            "\t",
            "-c bad",
            "  --help",
            "/exit",
            "!rm",
            "a\x1b[201~b",
            "hello\rbye",
            "a\0b",
        ] {
            assert!(task_prompt(input).is_err(), "{input:?}");
        }
        assert_eq!(
            task_prompt("  fix 'it'\r\nthen test\n").unwrap(),
            "fix 'it'\nthen test"
        );
        assert!(task_prompt(&"x".repeat(TASK_PROMPT_LIMIT)).is_ok());
        assert!(task_prompt(&"x".repeat(TASK_PROMPT_LIMIT + 1)).is_err());
    }

    #[test]
    fn bindings_keep_the_prompt_out_of_the_roster() {
        let binding = PaneTaskBinding::new(Uuid::new_v4(), 2, 10, "private instruction");
        assert!(binding.matches("private instruction\n"));
        assert!(!binding.matches("something else"));
        assert!(!serde_json::to_string(&binding)
            .unwrap()
            .contains("private instruction"));
    }
}
