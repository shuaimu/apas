//! Noninteractive control of a single prompt in a dashboard terminal.
//! These commands never start a daemon and never retry a POST.

use crate::{config::Config, project_join::http_base, Cli, DEFAULT_SERVER};
use anyhow::{bail, ensure, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use reqwest::{Client, RequestBuilder};
use shared::{PaneTask, PaneTaskStatus, Provider, ResumePaneTask, RunPaneTask};
use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum TaskProvider {
    Codex,
    Claude,
}

#[derive(Debug, Args)]
pub struct Target {
    /// Task UUID returned by apas run
    task_id: Uuid,
    /// Print one JSON object on stdout
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
pub enum TaskCommand {
    /// Start one prompt in a new terminal tab of a running APAS project
    Run {
        /// Terminal provider
        #[arg(long, value_enum, default_value = "codex")]
        provider: TaskProvider,
        /// Instruction, or - to read from stdin
        #[arg(long)]
        prompt: String,
        /// Target project UUID (default: nearest .apas in or above the working directory)
        #[arg(long)]
        project: Option<Uuid>,
        /// Target running machine UUID (default: this host for a local project)
        #[arg(long)]
        machine: Option<Uuid>,
        /// Print one JSON object on stdout
        #[arg(long)]
        json: bool,
    },
    /// Show the current turn and its result
    Status(Target),
    /// Wait for a final reply, failure, interruption or question
    ///
    /// Exits 0 for a completed turn, 1 on failure or interruption, 3 for
    /// a question and 124 on timeout. A timeout leaves the task running.
    Wait {
        #[command(flatten)]
        target: Target,
        /// Stop waiting after this many seconds without cancelling the task
        #[arg(long, value_name = "SECONDS", value_parser = clap::value_parser!(u32).range(1..))]
        timeout: Option<u32>,
        /// Require this exact turn number, as returned by run or resume
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        turn: Option<u32>,
    },
    /// Send another prompt to the same terminal conversation
    ///
    /// The previous turn must be completed or stopped. The task ID stays
    /// the same and the turn number increases.
    Resume {
        #[command(flatten)]
        target: Target,
        /// Instruction, or - to read from stdin
        #[arg(long)]
        prompt: String,
    },
    /// Interrupt the current task turn and leave its tab in the project
    ///
    /// Use wait to confirm whether the turn ended or was interrupted.
    Stop(Target),
}

impl TaskCommand {
    fn target(&self) -> (Uuid, bool) {
        let target = match self {
            Self::Run { json, .. } => return (Uuid::new_v4(), *json),
            Self::Status(target)
            | Self::Stop(target)
            | Self::Resume { target, .. }
            | Self::Wait { target, .. } => target,
        };
        (target.task_id, target.json)
    }
}

fn project_at(path: Option<&str>) -> Result<Uuid> {
    let dir = path
        .map(PathBuf::from)
        .map_or_else(std::env::current_dir, Ok)?;
    let dir = dir
        .canonicalize()
        .with_context(|| format!("Open {}", dir.display()))?;
    ensure!(dir.is_dir(), "{} is not a directory", dir.display());
    for folder in dir.ancestors() {
        let file = crate::project::get_apas_path(folder);
        if file.try_exists()? {
            return crate::project::read_project_id(folder).with_context(|| {
                format!("Cannot read the project identity from {}", file.display())
            });
        }
    }
    bail!("No .apas project found in {} or its parents. Use --project <UUID> or -d <project directory>", dir.display())
}

fn prompt_text(raw: &str) -> Result<String> {
    let text = if raw == "-" {
        let stdin = std::io::stdin();
        ensure!(!stdin.is_terminal(), "Pipe an instruction into --prompt -");
        let mut text = String::new();
        stdin
            .lock()
            .take(shared::TASK_PROMPT_LIMIT as u64 + 1)
            .read_to_string(&mut text)
            .context("Read prompt as UTF-8")?;
        ensure!(
            text.len() <= shared::TASK_PROMPT_LIMIT,
            "Prompt exceeds 16000 bytes"
        );
        text
    } else {
        raw.to_owned()
    };
    shared::task_prompt(&text).map_err(anyhow::Error::msg)
}

struct TaskClient {
    client: Client,
    base: String,
    token: String,
}

impl TaskClient {
    fn new(cli: &Cli, config: &Config) -> Result<Self> {
        ensure!(
            !cli.offline && !cli.remote && !cli.headless && !cli.hybrid && !cli.attach,
            "Task commands use the APAS server directly. Omit the project runtime mode flags"
        );
        let token = cli
            .token
            .clone()
            .or_else(|| std::env::var("APAS_TOKEN").ok())
            .or_else(|| config.remote.token.clone())
            .filter(|token| !token.trim().is_empty())
            .context("Sign in with apas login or supply APAS_TOKEN")?;
        let server = cli
            .server
            .as_deref()
            .or(config.remote.server.as_deref())
            .unwrap_or(DEFAULT_SERVER);
        let base = format!("{}/projects/tasks", http_base(server));
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .retry(reqwest::retry::never())
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            base,
            token,
        })
    }

    async fn send(&self, request: RequestBuilder, id: Uuid, mutation: bool) -> Result<PaneTask> {
        let uncertain = || {
            if mutation {
                format!("Task delivery is unconfirmed. Check 'apas status {id}' before retrying")
            } else {
                format!("Could not read task {id}")
            }
        };
        let response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .with_context(uncertain)?;
        let status = response.status();
        if !status.is_success() {
            let reason = response
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|body| body.get("error")?.as_str().map(str::to_owned))
                .unwrap_or_else(|| "Check the APAS server URL and version".into());
            bail!("APAS returned {status}. {reason}");
        }
        let result = response.json::<PaneTask>().await.with_context(uncertain)?;
        ensure!(result.task_id == id, "APAS returned a different task ID");
        Ok(result)
    }

    async fn get(&self, id: Uuid) -> Result<PaneTask> {
        self.send(self.client.get(format!("{}/{id}", self.base)), id, false)
            .await
    }

    async fn wait(&self, id: Uuid, mut turn: Option<u32>) -> Result<PaneTask> {
        loop {
            let task = self.get(id).await?;
            let expected = *turn.get_or_insert(task.turn);
            ensure!(
                task.turn == expected,
                "Task {id} changed to turn {} while waiting for turn {expected}",
                task.turn
            );
            if task.status.finished() || task.status == PaneTaskStatus::NeedsInput {
                return Ok(task);
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    async fn execute(
        &self,
        command: &TaskCommand,
        id: Uuid,
        dir: Option<&str>,
        config: &Config,
    ) -> Result<PaneTask> {
        match command {
            TaskCommand::Run {
                project,
                machine,
                provider,
                prompt,
                ..
            } => {
                let request = RunPaneTask {
                    task_id: id,
                    project_id: match project {
                        Some(id) => *id,
                        None => project_at(dir)?,
                    },
                    machine_id: machine.or_else(|| {
                        project
                            .is_none()
                            .then(|| config.daemon.resolved_machine_id())
                    }),
                    provider: match provider {
                        TaskProvider::Codex => Provider::Codex,
                        TaskProvider::Claude => Provider::Claude,
                    },
                    prompt: prompt_text(prompt)?,
                };
                self.send(self.client.post(&self.base).json(&request), id, true)
                    .await
            }
            TaskCommand::Status(_) => self.get(id).await,
            TaskCommand::Wait { turn, .. } => self.wait(id, *turn).await,
            TaskCommand::Resume { prompt, .. } => {
                let body = ResumePaneTask {
                    prompt: prompt_text(prompt)?,
                };
                self.send(
                    self.client
                        .post(format!("{}/{id}/resume", self.base))
                        .json(&body),
                    id,
                    true,
                )
                .await
            }
            TaskCommand::Stop(_) => {
                self.send(
                    self.client.post(format!("{}/{id}/stop", self.base)),
                    id,
                    true,
                )
                .await
            }
        }
    }
}

async fn perform(cli: &Cli, command: &TaskCommand, id: Uuid) -> Result<PaneTask> {
    let config = Config::load()?;
    let client = TaskClient::new(cli, &config)?;
    client
        .execute(command, id, cli.working_dir.as_deref(), &config)
        .await
}

pub async fn run(cli: &Cli, command: &TaskCommand) -> i32 {
    let (id, json) = command.target();
    let operation = perform(cli, command, id);
    let outcome = if let TaskCommand::Wait {
        timeout: Some(seconds),
        ..
    } = command
    {
        match tokio::time::timeout(Duration::from_secs((*seconds).into()), operation).await {
            Ok(result) => result,
            Err(_) => {
                let message = format!(
                    "Timed out waiting for task {id} after {seconds}s. The task was not cancelled"
                );
                if json {
                    println!(
                        "{}",
                        serde_json::json!({"task_id":id, "status":"timeout", "error":message})
                    );
                } else {
                    eprintln!("{message}");
                }
                return 124;
            }
        }
    } else {
        operation.await
    };

    let task = match outcome {
        Ok(task) => task,
        Err(error) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"task_id":id, "error":format!("{error:#}")})
                );
            } else {
                eprintln!("apas: {error:#}");
            }
            return 1;
        }
    };
    if json {
        println!(
            "{}",
            serde_json::to_string(&task).expect("task response is JSON")
        );
    } else {
        println!(
            "{}  {}  turn {}  pane {}",
            task.task_id,
            task.status.as_str(),
            task.turn,
            task.pane_id
        );
        if let Some(text) = task.result.as_deref().or(task.error.as_deref()) {
            println!("{text}");
        }
    }
    match (command, task.status) {
        (TaskCommand::Wait { .. }, PaneTaskStatus::NeedsInput) => 3,
        (TaskCommand::Wait { .. }, PaneTaskStatus::Stopped | PaneTaskStatus::Failed) => 1,
        (TaskCommand::Run { .. } | TaskCommand::Resume { .. }, PaneTaskStatus::Failed) => 1,
        _ => 0,
    }
}
