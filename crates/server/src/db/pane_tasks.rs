//! The head of a CLI task survives the command process and server restarts.
//! The normal pane history retains previous turns. Never store a pending
//! prompt here or redispatch it when a process starts.

use super::Database;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use shared::{PaneTask, PaneTaskBinding};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaskRecord {
    pub actor: Uuid,
    pub task: PaneTask,
    pub binding: PaneTaskBinding,
    pub conversation_id: Option<Uuid>,
    pub instance_id: Option<Uuid>,
    pub cursor: usize,
    pub submitted_at: chrono::DateTime<chrono::Utc>,
    pub revision: i64,
}

impl Database {
    pub(super) async fn create_pane_tasks_table(&self) -> Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS pane_tasks (
                task_id TEXT PRIMARY KEY,
                actor_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
                revision INTEGER NOT NULL,
                record TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Only the winner of a unique insert may launch the tab.
    pub(crate) async fn create_pane_task(&self, record: &TaskRecord) -> Result<bool> {
        let write = sqlx::query(
            "INSERT INTO pane_tasks(task_id, actor_id, project_id, revision, record)
             VALUES(?, ?, ?, ?, ?) ON CONFLICT(task_id) DO NOTHING",
        )
        .bind(record.task.task_id.to_string())
        .bind(record.actor.to_string())
        .bind(record.task.project_id.to_string())
        .bind(record.revision)
        .bind(serde_json::to_string(record)?)
        .execute(&self.pool)
        .await?;
        Ok(write.rows_affected() == 1)
    }

    pub(crate) async fn pane_task(&self, id: Uuid) -> Result<Option<TaskRecord>> {
        let row =
            sqlx::query_scalar::<_, String>("SELECT record FROM pane_tasks WHERE task_id = ?")
                .bind(id.to_string())
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|value| serde_json::from_str(&value)).transpose()?)
    }

    /// Claim the transition before dispatch. A pair of callers that observed
    /// the same previous turn cannot both send the next one.
    pub(crate) async fn replace_pane_task(&self, record: &mut TaskRecord) -> Result<bool> {
        let expected = record.revision;
        record.revision += 1;
        let write = sqlx::query(
            "UPDATE pane_tasks SET record = ?, revision = ?
             WHERE task_id = ? AND revision = ? AND actor_id = ? AND project_id = ?",
        )
        .bind(serde_json::to_string(record)?)
        .bind(record.revision)
        .bind(record.task.task_id.to_string())
        .bind(expected)
        .bind(record.actor.to_string())
        .bind(record.task.project_id.to_string())
        .execute(&self.pool)
        .await?;
        Ok(write.rows_affected() == 1)
    }
}
