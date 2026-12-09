use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::error::{Result, TodoError};
use crate::models::agent::{
    AgentInfo, ClaimTaskInput, CompleteTaskInput, HeartbeatInput, LogActivityInput,
    RequestOwnerInput, TaskActivity, UpdateProgressInput, VALID_ACTIVITY_KINDS,
    VALID_AGENT_STATUSES, VALID_SOURCES, VALID_STAGES,
};
use crate::models::task::{Task, TaskStatus};
use crate::storage::db::Database;

pub fn validate_stage(stage: &str) -> Result<()> {
    if VALID_STAGES.contains(&stage) {
        Ok(())
    } else {
        Err(TodoError::ValidationError(format!(
            "Invalid stage '{}', expected one of: {}",
            stage,
            VALID_STAGES.join(", ")
        )))
    }
}

pub fn validate_source(source: &str) -> Result<()> {
    if VALID_SOURCES.contains(&source) {
        Ok(())
    } else {
        Err(TodoError::ValidationError(format!(
            "Invalid source '{}', expected one of: {}",
            source,
            VALID_SOURCES.join(", ")
        )))
    }
}

pub fn validate_progress(progress: i32) -> Result<()> {
    if (0..=100).contains(&progress) {
        Ok(())
    } else {
        Err(TodoError::ValidationError(format!(
            "Progress must be 0-100, got {}",
            progress
        )))
    }
}

pub fn validate_agent_status(status: &str) -> Result<()> {
    if VALID_AGENT_STATUSES.contains(&status) {
        Ok(())
    } else {
        Err(TodoError::ValidationError(format!(
            "Invalid agent status '{}', expected one of: {}",
            status,
            VALID_AGENT_STATUSES.join(", ")
        )))
    }
}

pub fn validate_activity_kind(kind: &str) -> Result<()> {
    if VALID_ACTIVITY_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(TodoError::ValidationError(format!(
            "Invalid activity kind '{}', expected one of: {}",
            kind,
            VALID_ACTIVITY_KINDS.join(", ")
        )))
    }
}

fn require_actor(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TodoError::ValidationError(
            "agent/actor name cannot be empty".into(),
        ));
    }
    Ok(trimmed.to_string())
}

impl Database {
    /// 获取 SQLite `PRAGMA data_version`（其他连接写入后递增，用于低开销变更检测）。
    pub fn data_version(&self) -> Result<i64> {
        let ver: i64 = self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))?;
        Ok(ver)
    }

    /// 写入一条任务活动日志。
    pub fn record_activity(
        &self,
        task_id: &str,
        actor: &str,
        kind: &str,
        message: Option<&str>,
        progress: Option<i32>,
    ) -> Result<TaskActivity> {
        let actor = require_actor(actor)?;
        validate_activity_kind(kind)?;
        if let Some(p) = progress {
            validate_progress(p)?;
        }
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let msg = message
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());

        self.conn.execute(
            "INSERT INTO task_activity (id, task_id, actor, kind, message, progress, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![id, task_id, actor, kind, msg, progress, now],
        )?;

        Ok(TaskActivity {
            id,
            task_id: task_id.to_string(),
            actor,
            kind: kind.to_string(),
            message: msg,
            progress,
            created_at: now,
        })
    }

    /// 按时间正序查询任务的活动时间线。
    pub fn list_task_activities(
        &self,
        task_id: &str,
        limit: Option<u32>,
    ) -> Result<Vec<TaskActivity>> {
        let limit = limit.unwrap_or(100).clamp(1, 500) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, actor, kind, message, progress, created_at
             FROM task_activity
             WHERE task_id = ?1
             ORDER BY created_at ASC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![task_id, limit], |row| {
            Ok(TaskActivity {
                id: row.get(0)?,
                task_id: row.get(1)?,
                actor: row.get(2)?,
                kind: row.get(3)?,
                message: row.get(4)?,
                progress: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// 按时间倒序查询某个 Bot 的最近活动。
    pub fn list_agent_activities(
        &self,
        agent: &str,
        limit: Option<u32>,
    ) -> Result<Vec<TaskActivity>> {
        let agent = require_actor(agent)?;
        let limit = limit.unwrap_or(50).clamp(1, 500) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, actor, kind, message, progress, created_at
             FROM task_activity
             WHERE actor = ?1
             ORDER BY created_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![agent, limit], |row| {
            Ok(TaskActivity {
                id: row.get(0)?,
                task_id: row.get(1)?,
                actor: row.get(2)?,
                kind: row.get(3)?,
                message: row.get(4)?,
                progress: row.get(5)?,
                created_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// 更新或注册 Agent 心跳状态。
    pub fn upsert_agent_heartbeat(&self, input: HeartbeatInput) -> Result<AgentInfo> {
        let name = require_actor(&input.agent)?;
        let status = match input.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => {
                validate_agent_status(s)?;
                Some(s.to_string())
            }
            None => None,
        };
        if let Some(ref tid) = input.current_task_id {
            if !tid.trim().is_empty() {
                let _ = self.get_task(tid.trim())?;
            }
        }
        let now = Utc::now().to_rfc3339();

        let existing: Option<(String, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT role, status, current_task_id FROM agents WHERE name = ?1",
                params![name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        if let Some((old_role, old_status, old_task_id)) = existing {
            let role = input
                .role
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or(old_role);
            let next_status = status.unwrap_or(old_status);
            let current_task_id = match input.current_task_id {
                Some(ref t) if t.trim().is_empty() => None,
                Some(t) => Some(t.trim().to_string()),
                None => old_task_id,
            };
            self.conn.execute(
                "UPDATE agents
                 SET role = ?1, status = ?2, current_task_id = ?3, last_heartbeat_at = ?4, updated_at = ?5
                 WHERE name = ?6",
                params![role, next_status, current_task_id, now, now, name],
            )?;
        } else {
            let role = input
                .role
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let next_status = status.unwrap_or_else(|| "idle".to_string());
            let current_task_id = input
                .current_task_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            self.conn.execute(
                "INSERT INTO agents (name, role, status, current_task_id, last_heartbeat_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![name, role, next_status, current_task_id, now, now, now],
            )?;
        }

        self.get_agent(&name)
    }

    pub fn get_agent(&self, name: &str) -> Result<AgentInfo> {
        let name = require_actor(name)?;
        self.conn
            .query_row(
                "SELECT a.name, a.role, a.status, a.current_task_id,
                        t.title, t.stage, t.progress,
                        a.last_heartbeat_at, a.created_at, a.updated_at
                 FROM agents a
                 LEFT JOIN tasks t ON t.id = a.current_task_id AND t.deleted_at IS NULL
                 WHERE a.name = ?1",
                params![name],
                |row| {
                    Ok(AgentInfo {
                        name: row.get(0)?,
                        role: row.get(1)?,
                        status: row.get(2)?,
                        current_task_id: row.get(3)?,
                        current_task_title: row.get(4)?,
                        current_task_stage: row.get(5)?,
                        current_task_progress: row.get(6)?,
                        last_heartbeat_at: row.get(7)?,
                        created_at: row.get(8)?,
                        updated_at: row.get(9)?,
                    })
                },
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    TodoError::NotFound(format!("Agent '{}' not found", name))
                }
                _ => e.into(),
            })
    }

    pub fn list_agents(&self) -> Result<Vec<AgentInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT a.name, a.role, a.status, a.current_task_id,
                    t.title, t.stage, t.progress,
                    a.last_heartbeat_at, a.created_at, a.updated_at
             FROM agents a
             LEFT JOIN tasks t ON t.id = a.current_task_id AND t.deleted_at IS NULL
             ORDER BY
                CASE a.status WHEN 'working' THEN 0 WHEN 'blocked' THEN 1 ELSE 2 END,
                COALESCE(a.last_heartbeat_at, '') DESC,
                a.name ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(AgentInfo {
                name: row.get(0)?,
                role: row.get(1)?,
                status: row.get(2)?,
                current_task_id: row.get(3)?,
                current_task_title: row.get(4)?,
                current_task_stage: row.get(5)?,
                current_task_progress: row.get(6)?,
                last_heartbeat_at: row.get(7)?,
                created_at: row.get(8)?,
                updated_at: row.get(9)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Bot 认领任务：设 assignee=agent, stage=planning(默认), 状态若为 todo 则走 update_task_status 转为 in_progress。
    pub fn claim_task(&self, input: ClaimTaskInput) -> Result<Task> {
        let agent = require_actor(&input.agent)?;
        let stage = input
            .stage
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("planning")
            .to_string();
        validate_stage(&stage)?;

        let task = self.get_task(&input.task_id)?;
        if task.deleted_at.is_some() {
            return Err(TodoError::ValidationError(
                "Cannot claim a deleted task".into(),
            ));
        }

        if task.status == TaskStatus::Todo {
            self.update_task_status(&input.task_id, TaskStatus::InProgress)?;
        }

        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE tasks SET assignee = ?1, stage = ?2, updated_at = ?3, revision = revision + 1 WHERE id = ?4",
            params![agent, stage, now, input.task_id],
        )?;

        self.upsert_agent_heartbeat(HeartbeatInput {
            agent: agent.clone(),
            role: None,
            status: Some("working".to_string()),
            current_task_id: Some(input.task_id.clone()),
        })?;

        self.record_activity(
            &input.task_id,
            &agent,
            "claim",
            input.message.as_deref().or(Some("认领任务")),
            Some(task.progress),
        )?;

        self.get_task(&input.task_id)
    }

    /// Bot 更新任务进度与阶段。
    pub fn update_progress(&self, input: UpdateProgressInput) -> Result<Task> {
        let agent = require_actor(&input.agent)?;
        if input.progress.is_none() && input.stage.is_none() && input.message.is_none() {
            return Err(TodoError::ValidationError(
                "At least one of progress, stage, or message is required".into(),
            ));
        }
        if let Some(p) = input.progress {
            validate_progress(p)?;
        }
        let next_stage = match input.stage.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => {
                validate_stage(s)?;
                Some(s.to_string())
            }
            None => None,
        };

        let task = self.get_task(&input.task_id)?;
        if task.deleted_at.is_some() {
            return Err(TodoError::ValidationError(
                "Cannot update progress of a deleted task".into(),
            ));
        }

        if task.status == TaskStatus::Todo
            && (input.progress.unwrap_or(0) > 0
                || next_stage
                    .as_deref()
                    .map(|s| s != "waiting_owner")
                    .unwrap_or(false))
        {
            self.update_task_status(&input.task_id, TaskStatus::InProgress)?;
        }

        let final_progress = input.progress.unwrap_or(task.progress);
        let final_stage = next_stage.clone().or(task.stage.clone());
        let now = Utc::now().to_rfc3339();

        self.conn.execute(
            "UPDATE tasks SET progress = ?1, stage = ?2, updated_at = ?3, revision = revision + 1 WHERE id = ?4",
            params![final_progress, final_stage, now, input.task_id],
        )?;

        let agent_status = if final_stage.as_deref() == Some("waiting_owner") {
            "blocked"
        } else {
            "working"
        };
        self.upsert_agent_heartbeat(HeartbeatInput {
            agent: agent.clone(),
            role: None,
            status: Some(agent_status.to_string()),
            current_task_id: Some(input.task_id.clone()),
        })?;

        let kind = if input.progress.is_some() {
            "progress"
        } else {
            "stage"
        };
        self.record_activity(
            &input.task_id,
            &agent,
            kind,
            input.message.as_deref(),
            Some(final_progress),
        )?;

        self.get_task(&input.task_id)
    }

    /// Bot 写入活动日志。
    pub fn log_activity(&self, input: LogActivityInput) -> Result<TaskActivity> {
        let agent = require_actor(&input.agent)?;
        let msg = input.message.trim();
        if msg.is_empty() {
            return Err(TodoError::ValidationError(
                "Activity message cannot be empty".into(),
            ));
        }
        let kind = input
            .kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("log");
        validate_activity_kind(kind)?;

        let task = self.get_task(&input.task_id)?;
        let activity = self.record_activity(
            &input.task_id,
            &agent,
            kind,
            Some(msg),
            Some(task.progress),
        )?;

        // 顺带刷新心跳（若 Agent 已存在或首次发言）
        let _ = self.upsert_agent_heartbeat(HeartbeatInput {
            agent,
            role: None,
            status: None,
            current_task_id: None,
        });

        Ok(activity)
    }

    /// Bot 请求主人确认：stage=waiting_owner, assignee=me，并记录活动。
    pub fn request_owner(&self, input: RequestOwnerInput) -> Result<Task> {
        let agent = require_actor(&input.agent)?;
        let msg = input.message.trim();
        if msg.is_empty() {
            return Err(TodoError::ValidationError(
                "request_owner requires a message explaining what the owner needs to do".into(),
            ));
        }

        let task = self.get_task(&input.task_id)?;
        if task.deleted_at.is_some() {
            return Err(TodoError::ValidationError(
                "Cannot request owner on a deleted task".into(),
            ));
        }

        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE tasks SET stage = 'waiting_owner', assignee = 'me', updated_at = ?1, revision = revision + 1 WHERE id = ?2",
            params![now, input.task_id],
        )?;

        // 若该任务是此 Bot 当前任务，Bot 置为 idle（等待主人处理）
        let _ = self.conn.execute(
            "UPDATE agents SET status = 'idle', last_heartbeat_at = ?1, updated_at = ?1
             WHERE name = ?2 AND current_task_id = ?3",
            params![now, agent, input.task_id],
        );

        self.record_activity(
            &input.task_id,
            &agent,
            "request_owner",
            Some(msg),
            Some(task.progress),
        )?;

        self.get_task(&input.task_id)
    }

    /// Bot 标记任务完成：走统一的 update_task_status(Completed)，并设 progress=100, stage=done。
    pub fn complete_task(&self, input: CompleteTaskInput) -> Result<Task> {
        let agent = require_actor(&input.agent)?;
        let task = self.get_task(&input.task_id)?;
        if task.deleted_at.is_some() {
            return Err(TodoError::ValidationError(
                "Cannot complete a deleted task".into(),
            ));
        }

        self.update_task_status(&input.task_id, TaskStatus::Completed)?;

        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE tasks SET progress = 100, stage = 'done', updated_at = ?1, revision = revision + 1 WHERE id = ?2",
            params![now, input.task_id],
        )?;

        let _ = self.conn.execute(
            "UPDATE agents SET status = 'idle', current_task_id = NULL, last_heartbeat_at = ?1, updated_at = ?1
             WHERE name = ?2 AND current_task_id = ?3",
            params![now, agent, input.task_id],
        );

        self.record_activity(
            &input.task_id,
            &agent,
            "complete",
            input.message.as_deref().or(Some("任务完成")),
            Some(100),
        )?;

        self.get_task(&input.task_id)
    }

    /// 我的待办：assignee='me' 的未完成任务 + 所有 stage='waiting_owner' 的任务（置顶）。
    pub fn list_my_todo_tasks(&self) -> Result<Vec<Task>> {
        let sql = format!(
            "SELECT {} FROM tasks
             WHERE deleted_at IS NULL
               AND parent_id IS NULL
               AND status != 'completed'
               AND (assignee = 'me' OR stage = 'waiting_owner')
             ORDER BY
               CASE WHEN stage = 'waiting_owner' THEN 0 ELSE 1 END,
               priority DESC,
               sort_order ASC,
               created_at DESC",
            crate::storage::db::TASK_COLUMNS_WITHOUT_ATTACHMENTS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let iter = stmt.query_map([], Self::map_task)?;
        let mut items = Vec::new();
        for row in iter {
            items.push(row?);
        }
        self.attach_remote_info(&mut items);
        self.hydrate_content_markdown(&mut items);
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::task::{CreateTaskInput, TaskQuery};
    use std::path::PathBuf;

    fn temp_db(name: &str) -> (Database, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "lizl-agent-test-{}-{}",
            name,
            Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tasks.db");
        let db = Database::new(&path).expect("open db");
        (db, dir)
    }

    #[test]
    fn migration_v17_sets_defaults_and_creates_tables() {
        let (db, dir) = temp_db("v17");
        let version: i32 = db
            .conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 17);

        let task = db
            .create_task(CreateTaskInput {
                title: "测试默认字段".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(task.assignee, "me");
        assert_eq!(task.source, "me");
        assert_eq!(task.progress, 0);
        assert_eq!(task.stage, None);
        assert_eq!(task.external_ref, None);

        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn agent_workflow_claim_progress_log_request_owner_complete() {
        let (db, dir) = temp_db("workflow");
        let task = db
            .create_task(CreateTaskInput {
                title: "实现看板功能".into(),
                source: Some("agent".into()),
                external_ref: Some("item-42".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(task.source, "agent");
        assert_eq!(task.external_ref.as_deref(), Some("item-42"));

        // 1. 认领
        let claimed = db
            .claim_task(ClaimTaskInput {
                task_id: task.id.clone(),
                agent: "dev-bot".into(),
                stage: Some("planning".into()),
                message: Some("开始规划方案".into()),
            })
            .unwrap();
        assert_eq!(claimed.assignee, "dev-bot");
        assert_eq!(claimed.stage.as_deref(), Some("planning"));
        assert_eq!(claimed.status, TaskStatus::InProgress);
        assert!(claimed.started_at.is_some(), "认领应走统一入口自动打点 started_at");

        let agents = db.list_agents().unwrap();
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0].name, "dev-bot");
        assert_eq!(agents[0].status, "working");
        assert_eq!(agents[0].current_task_title.as_deref(), Some("实现看板功能"));

        // 2. 更新进度
        let updated = db
            .update_progress(UpdateProgressInput {
                task_id: task.id.clone(),
                agent: "dev-bot".into(),
                progress: Some(60),
                stage: Some("developing".into()),
                message: Some("完成后端 API".into()),
            })
            .unwrap();
        assert_eq!(updated.progress, 60);
        assert_eq!(updated.stage.as_deref(), Some("developing"));

        // 3. 写日志
        let act = db
            .log_activity(LogActivityInput {
                task_id: task.id.clone(),
                agent: "dev-bot".into(),
                message: "单测全部通过".into(),
                kind: None,
            })
            .unwrap();
        assert_eq!(act.kind, "log");

        // 4. 请求主人确认 -> 应出现在「我的待办」并置顶
        let _owner_task = db
            .create_task(CreateTaskInput {
                title: "主人自己的任务".into(),
                ..Default::default()
            })
            .unwrap();
        let waiting = db
            .request_owner(RequestOwnerInput {
                task_id: task.id.clone(),
                agent: "dev-bot".into(),
                message: "请确认 PR #10 是否可以合并".into(),
            })
            .unwrap();
        assert_eq!(waiting.stage.as_deref(), Some("waiting_owner"));
        assert_eq!(waiting.assignee, "me");

        let my_todos = db.list_my_todo_tasks().unwrap();
        assert_eq!(my_todos.len(), 2);
        assert_eq!(my_todos[0].id, task.id, "waiting_owner 应置顶");

        // 5. 完成任务
        let done = db
            .complete_task(CompleteTaskInput {
                task_id: task.id.clone(),
                agent: "dev-bot".into(),
                message: Some("已合并并关闭".into()),
            })
            .unwrap();
        assert_eq!(done.status, TaskStatus::Completed);
        assert_eq!(done.progress, 100);
        assert_eq!(done.stage.as_deref(), Some("done"));
        assert!(done.completed_at.is_some());

        let timeline = db.list_task_activities(&task.id, None).unwrap();
        assert_eq!(timeline.len(), 5);
        assert_eq!(timeline[0].kind, "claim");
        assert_eq!(timeline[1].kind, "progress");
        assert_eq!(timeline[2].kind, "log");
        assert_eq!(timeline[3].kind, "request_owner");
        assert_eq!(timeline[4].kind, "complete");

        // 6. 查询过滤
        let filtered = db
            .list_tasks(TaskQuery {
                source: Some("agent".into()),
                stage: Some("done".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(filtered.total, 1);

        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn validation_rejects_invalid_stage_and_progress() {
        let (db, dir) = temp_db("validation");
        let task = db
            .create_task(CreateTaskInput {
                title: "校验测试".into(),
                ..Default::default()
            })
            .unwrap();

        assert!(db
            .update_progress(UpdateProgressInput {
                task_id: task.id.clone(),
                agent: "bot".into(),
                progress: Some(120),
                stage: None,
                message: None,
            })
            .is_err());

        assert!(db
            .update_progress(UpdateProgressInput {
                task_id: task.id,
                agent: "bot".into(),
                progress: None,
                stage: Some("invalid_stage".into()),
                message: None,
            })
            .is_err());

        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}

