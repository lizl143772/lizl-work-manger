use chrono::{Duration, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Row};
use std::path::Path;
use std::str::FromStr;
use uuid::Uuid;

use crate::error::{Result, TodoError};
use crate::models::password::{
    CreatePasswordInput, PasswordCategory, PasswordEntry, PasswordPage, PasswordQuery,
    UpdatePasswordInput,
};
use crate::models::project::{CreateProjectInput, Project, TaskCountsSummary, UpdateProjectInput};
use crate::models::task::{
    ActivityItem, BreakdownBucket, CreateTaskInput, DailyActivity, Task, TaskPage, TaskQuery,
    TaskStats, TaskStatus,
};
use crate::storage::schema;

/// 日历每天最多附带多少条任务摘要（供格子内缩略展示 + 悬停提示）。
/// 格子实际能铺几条取决于窗口高度，前端自行截断，这里给足余量。
const CALENDAR_ITEMS_PER_DAY: usize = 10;

/// 任务行的标准列清单。`map_task` 依赖这个顺序，新增字段时**只改这里**，
/// 并把 `map_task` 的索引对应上，避免散落各处的 SELECT 漏列。
const TASK_COLUMNS: &str = "id, project_id, parent_id, title, description, status, priority, due_date, completed_at, started_at, deleted_at, attachments, time_spent, sort_order, created_at, updated_at, revision, personal_note, content_format, content_hash, last_synced_desc_hash, remote_desc_conflict, assignee, source, progress, stage, external_ref";

/// 回收站/列表用：附件是粘贴图片的 base64，可能几百 KB，列表不展示图片就不取它
pub(crate) const TASK_COLUMNS_WITHOUT_ATTACHMENTS: &str = "id, project_id, parent_id, title, description, status, priority, due_date, completed_at, started_at, deleted_at, NULL AS attachments, time_spent, sort_order, created_at, updated_at, revision, personal_note, content_format, content_hash, last_synced_desc_hash, remote_desc_conflict, assignee, source, progress, stage, external_ref";

/// 顶层任务（不含子任务）的过滤条件。
///
/// 子任务是主任务的展开明细，不参与列表、计数、日历与统计等**全局聚合**，
/// 否则侧栏计数与日历会被子任务撑大，失去「一件事」的语义。
const TOP_LEVEL_FILTER: &str = "parent_id IS NULL";

/// 密码行的标准列清单。`map_password` 依赖这个顺序，新增字段时**只改这里**，
/// 并把 `map_password` 的索引对应上。
const PASSWORD_COLUMNS: &str =
    "id, name, username, password, category, note, url, created_at, updated_at";

/// 密码记录的最大长度限制（与 schema 里的 CHECK 约束保持一致）。
const PASSWORD_NAME_MAX: usize = 200;
const PASSWORD_SECRET_MAX: usize = 500;
const PASSWORD_CATEGORY_MAX: usize = 50;
const PASSWORD_URL_MAX: usize = 500;

/// 由「起点」与完成时刻推导耗时（分钟）。
///
/// 起点优先传 `started_at`（实际开始），没有才传 `due_date`（任务时间/预定）。
/// 口径与前端 `TaskItem.vue` 的 `autoTimeSpent` 保持一致：差值四舍五入到分钟，
/// 并夹到非负（提前完成算 0）。起点缺失或格式无法解析时返回 `None`，
/// 由调用方决定是否沿用原值。
///
/// 注意库里的时间戳格式并不统一（Rust 写的是 `+00:00` 纳秒精度，
/// 前端回写的是 `Z` 毫秒精度），`parse_from_rfc3339` 对两者都能解析。
fn compute_time_spent(origin: Option<&str>, completed_at: chrono::DateTime<Utc>) -> Option<i32> {
    let start = chrono::DateTime::parse_from_rfc3339(origin?).ok()?;
    let seconds = (completed_at - start.with_timezone(&Utc)).num_seconds();
    Some(((seconds as f64) / 60.0).round().max(0.0) as i32)
}

/// 标题关键字过滤：trim 后为空则不加条件。`list_tasks` 与回收站列表共用，
/// 避免两套 LIKE 拼接各自漂移。
fn push_keyword_filter(sql: &mut String, count_sql: &mut String, keyword: Option<String>) {
    if let Some(kw) = keyword {
        let kw = kw.trim();
        if !kw.is_empty() {
            let like = format!("%{}%", kw.replace('\'', "''"));
            let cond = format!(" AND title LIKE '{}'", like);
            sql.push_str(&cond);
            count_sql.push_str(&cond);
        }
    }
}

/// 密码条目的名称：去首尾空白 + 必填 + 长度上限。
fn normalize_password_name(raw: &str) -> Result<String> {
    let name = raw.trim().to_string();
    if name.is_empty() {
        return Err(TodoError::ValidationError("名称不能为空".into()));
    }
    if name.chars().count() > PASSWORD_NAME_MAX {
        return Err(TodoError::ValidationError(format!(
            "名称不能超过 {} 个字符",
            PASSWORD_NAME_MAX
        )));
    }
    Ok(name)
}

/// 密码本体：必填，但**刻意不做 trim** —— 密码首尾的空格是有意义的，
/// 不能被静默改掉。
fn normalize_password_secret(raw: &str) -> Result<String> {
    if raw.is_empty() {
        return Err(TodoError::ValidationError("密码不能为空".into()));
    }
    if raw.chars().count() > PASSWORD_SECRET_MAX {
        return Err(TodoError::ValidationError(format!(
            "密码不能超过 {} 个字符",
            PASSWORD_SECRET_MAX
        )));
    }
    Ok(raw.to_string())
}

/// 可选的单行文本字段（账号 / 分类 / 地址）：去首尾空白，空串 → None，超长报错。
fn normalize_optional_text(raw: Option<String>, max: usize, label: &str) -> Result<Option<String>> {
    let Some(s) = raw else { return Ok(None) };
    let t = s.trim().to_string();
    if t.is_empty() {
        return Ok(None);
    }
    if t.chars().count() > max {
        return Err(TodoError::ValidationError(format!(
            "{}不能超过 {} 个字符",
            label, max
        )));
    }
    Ok(Some(t))
}

/// 备注：保留原文（含换行），只用 trim 判断是否为空；空串 → None。
fn normalize_optional_note(raw: Option<String>) -> Option<String> {
    match raw {
        Some(s) if !s.trim().is_empty() => Some(s),
        _ => None,
    }
}

pub struct Database {
    pub(crate) conn: Connection,
}

impl Database {
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::open_with_options(path, true)
    }

    /// 仅打开已存在的数据库文件（不含 SQLITE_OPEN_CREATE），防止失效路径静默新建空库。
    pub fn open_existing<P: AsRef<Path>>(path: P) -> Result<Self> {
        Self::open_with_options(path, false)
    }

    pub fn open_with_options<P: AsRef<Path>>(path: P, create: bool) -> Result<Self> {
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI;
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let mut conn = Connection::open_with_flags(path, flags)?;

        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;

        schema::migrate(&mut conn)?;

        let mut db = Self { conn };
        db.init_default_projects()?;
        db.init_data_space_meta()?;
        db.backfill_content_metadata()?;

        Ok(db)
    }

    fn init_default_projects(&mut self) -> Result<()> {
        let count: i32 = self
            .conn
            .query_row("SELECT COUNT(*) FROM projects", [], |row| row.get(0))?;

        if count == 0 {
            let now = Utc::now().to_rfc3339();

            let inbox_id = Uuid::new_v4().to_string();
            self.conn.execute(
                "INSERT INTO projects (id, name, color, icon, is_default, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![inbox_id, "收件箱", "#3b82f6", "inbox", 1, now, now],
            )?;

            let work_id = Uuid::new_v4().to_string();
            self.conn.execute(
                "INSERT INTO projects (id, name, color, icon, is_default, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![work_id, "工作", "#ef4444", "briefcase", 0, now, now],
            )?;

            let life_id = Uuid::new_v4().to_string();
            self.conn.execute(
                "INSERT INTO projects (id, name, color, icon, is_default, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![life_id, "生活", "#10b981", "user", 0, now, now],
            )?;
        }
        Ok(())
    }

    pub fn get_default_project_id(&self) -> Result<String> {
        self.conn
            .query_row("SELECT id FROM projects WHERE is_default = 1", [], |row| {
                row.get(0)
            })
            .map_err(|e| e.into())
    }

    fn map_project(row: &Row) -> rusqlite::Result<Project> {
        Ok(Project {
            id: row.get(0)?,
            name: row.get(1)?,
            color: row.get(2)?,
            icon: row.get(3)?,
            is_default: row.get::<_, i32>(4)? == 1,
            is_archived: row.get::<_, i32>(5)? == 1,
            sort_order: row.get(6)?,
            created_at: row.get(7)?,
            updated_at: row.get(8)?,
        })
    }

    pub fn list_projects(&self, include_archived: bool) -> Result<Vec<Project>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, color, icon, is_default, is_archived, sort_order, created_at, updated_at
             FROM projects WHERE (?1 OR is_archived = 0) ORDER BY is_default DESC, sort_order ASC, created_at ASC"
        )?;

        let iter = stmt.query_map(params![include_archived], Self::map_project)?;
        let mut projects = Vec::new();
        for proj in iter {
            projects.push(proj?);
        }
        Ok(projects)
    }

    pub fn create_project(&self, input: CreateProjectInput) -> Result<Project> {
        let name = input.name.trim().to_string();
        if name.is_empty() || name.len() > 50 {
            return Err(TodoError::ValidationError(
                "Project name must be 1-50 characters".into(),
            ));
        }

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();

        self.conn.execute(
            "INSERT INTO projects (id, name, color, icon, is_default, is_archived, sort_order, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 0, 0, 0, ?5, ?6)",
            params![
                id,
                name,
                input.color.unwrap_or_else(|| "#3b82f6".into()),
                input.icon.unwrap_or_else(|| "folder".into()),
                now,
                now
            ],
        ).map_err(|e| match e {
            rusqlite::Error::SqliteFailure(err, _) if err.code == rusqlite::ffi::ErrorCode::ConstraintViolation => {
                TodoError::Conflict("Project name already exists".into())
            }
            _ => e.into()
        })?;

        self.get_project(&id)
    }

    pub fn get_project(&self, id: &str) -> Result<Project> {
        self.conn.query_row(
            "SELECT id, name, color, icon, is_default, is_archived, sort_order, created_at, updated_at FROM projects WHERE id = ?1",
            params![id],
            Self::map_project,
        ).map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => TodoError::NotFound(format!("Project {} not found", id)),
            _ => e.into()
        })
    }

    pub fn update_project(&self, id: &str, input: UpdateProjectInput) -> Result<Project> {
        let proj = self.get_project(id)?;
        if proj.is_default && input.name.is_some() {
            return Err(TodoError::ValidationError("Cannot rename inbox".into()));
        }

        let name = input.name.unwrap_or(proj.name).trim().to_string();
        if name.is_empty() || name.len() > 50 {
            return Err(TodoError::ValidationError(
                "Project name must be 1-50 characters".into(),
            ));
        }

        let color = input.color.unwrap_or(proj.color);
        let icon = input.icon.unwrap_or(proj.icon);
        let sort_order = input.sort_order.unwrap_or(proj.sort_order);
        let now = Utc::now().to_rfc3339();

        self.conn.execute(
            "UPDATE projects SET name = ?1, color = ?2, icon = ?3, sort_order = ?4, updated_at = ?5 WHERE id = ?6",
            params![name, color, icon, sort_order, now, id],
        )?;

        self.get_project(id)
    }

    pub fn archive_project(&self, id: &str) -> Result<Project> {
        let proj = self.get_project(id)?;
        if proj.is_default {
            return Err(TodoError::ValidationError("Cannot archive inbox".into()));
        }

        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE projects SET is_archived = 1, updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        self.get_project(id)
    }

    pub fn delete_project(&mut self, id: &str) -> Result<()> {
        let proj = self.get_project(id)?;
        if proj.is_default {
            return Err(TodoError::ValidationError("Cannot delete inbox".into()));
        }
        let default_id = self.get_default_project_id()?;
        let tx = self.conn.transaction()?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE tasks SET project_id = ?1, updated_at = ?2 WHERE project_id = ?3",
            params![default_id, now, id],
        )?;
        tx.execute("DELETE FROM projects WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn map_task(row: &Row) -> rusqlite::Result<Task> {
        let status_str: String = row.get(5)?;
        Ok(Task {
            id: row.get(0)?,
            project_id: row.get(1)?,
            parent_id: row.get(2)?,
            title: row.get(3)?,
            description: row.get(4)?,
            status: TaskStatus::from_str(&status_str).unwrap_or(TaskStatus::Todo),
            priority: row.get(6)?,
            due_date: row.get(7)?,
            completed_at: row.get(8)?,
            started_at: row.get(9)?,
            deleted_at: row.get(10)?,
            attachments: row.get(11)?,
            time_spent: row.get(12)?,
            sort_order: row.get(13)?,
            created_at: row.get(14)?,
            updated_at: row.get(15)?,
            revision: row.get(16)?,
            personal_note: row.get(17)?,
            remote: None,
            content_format: row.get(18)?,
            content_hash: row.get(19)?,
            last_synced_desc_hash: row.get(20)?,
            remote_desc_conflict: row.get::<_, i32>(21)? != 0,
            description_markdown: None,
            assignee: row.get::<_, Option<String>>(22)?.unwrap_or_else(|| "me".to_string()),
            source: row.get::<_, Option<String>>(23)?.unwrap_or_else(|| "me".to_string()),
            progress: row.get::<_, Option<i32>>(24)?.unwrap_or(0),
            stage: row.get(25)?,
            external_ref: row.get(26)?,
        })
    }

    pub fn get_task(&self, id: &str) -> Result<Task> {
        let mut task = self
            .conn
            .query_row(
                &format!("SELECT {} FROM tasks WHERE id = ?1", TASK_COLUMNS),
                params![id],
                Self::map_task,
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    TodoError::NotFound(format!("Task {} not found", id))
                }
                _ => e.into(),
            })?;
        self.attach_remote_info(std::slice::from_mut(&mut task));
        self.hydrate_content_markdown(std::slice::from_mut(&mut task));
        Ok(task)
    }

    fn map_password(row: &Row) -> rusqlite::Result<PasswordEntry> {
        Ok(PasswordEntry {
            id: row.get(0)?,
            name: row.get(1)?,
            username: row.get(2)?,
            password: row.get(3)?,
            category: row.get(4)?,
            note: row.get(5)?,
            url: row.get(6)?,
            created_at: row.get(7)?,
            updated_at: row.get(8)?,
        })
    }

    pub fn create_task(&self, input: CreateTaskInput) -> Result<Task> {
        self.create_task_with_format(input, None)
    }

    /// 创建本地任务，并显式声明正文格式（markdown / plain）。
    /// 不接受 html：HTML 只能来自远端同步，避免绕过统一清洗入口。
    pub fn create_task_with_format(
        &self,
        input: CreateTaskInput,
        content_format: Option<&str>,
    ) -> Result<Task> {
        let title = input.title.trim().to_string();
        if title.is_empty() || title.len() > 500 {
            return Err(TodoError::ValidationError(
                "Title must be 1-500 characters".into(),
            ));
        }

        // 传了 parent_id 就是子任务：项目继承父任务，且只允许一层嵌套
        // （子任务不能再有子任务，否则卡片里会套卡片，很难用）。
        let parent = match input.parent_id.as_deref() {
            Some(pid) => {
                let parent = self.get_task(pid)?;
                if parent.parent_id.is_some() {
                    return Err(TodoError::ValidationError(
                        "Subtasks cannot have their own subtasks".into(),
                    ));
                }
                Some(parent)
            }
            None => None,
        };

        let project_id = match &parent {
            Some(p) => p.project_id.clone(),
            None => input
                .project_id
                .unwrap_or_else(|| self.get_default_project_id().unwrap()),
        };
        let _proj = self.get_project(&project_id)?;

        let priority = input.priority.unwrap_or(0);
        if priority > 3 {
            return Err(TodoError::ValidationError("Priority must be 0-3".into()));
        }

        // 本地写入默认 markdown；plain 用于纯文本。html 只允许同步写入。
        let format = match crate::services::content::ContentFormat::parse(content_format) {
            crate::services::content::ContentFormat::Html => {
                return Err(TodoError::ValidationError(
                    "本地创建不接受 html 正文；请使用 markdown 或 plain".into(),
                ))
            }
            crate::services::content::ContentFormat::Plain => "plain",
            _ => "markdown",
        };
        let content_hash =
            crate::services::content::compute_content_hash(format, input.description.as_deref());

        let assignee = input
            .assignee
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("me")
            .to_string();
        let source = input
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("me")
            .to_string();
        crate::storage::agent::validate_source(&source)?;
        let progress = input.progress.unwrap_or(0);
        crate::storage::agent::validate_progress(progress)?;
        let stage = input
            .stage
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        if let Some(ref st) = stage {
            crate::storage::agent::validate_stage(st)?;
        }
        let external_ref = input
            .external_ref
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();

        self.conn.execute(
            "INSERT INTO tasks (id, project_id, parent_id, title, description, status, priority, content_format, content_hash, assignee, source, progress, stage, external_ref, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'todo', ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![id, project_id, input.parent_id, title, input.description, priority, format, content_hash, assignee, source, progress, stage, external_ref, now, now],
        )?;

        self.get_task(&id)
    }

    pub(crate) fn apply_status_transition_row(
        &self,
        task: &Task,
        status: TaskStatus,
        now_dt: chrono::DateTime<Utc>,
    ) -> Result<()> {
        let status_str = status.to_string();
        let now = now_dt.to_rfc3339();

        let completed_at = if status == TaskStatus::Completed {
            Some(now.clone())
        } else {
            None
        };

        // 实际开始时间：
        // - 首次进入「进行中」时打点（已有值就保留，避免来回切换把起点冲掉）
        // - 退回「待办」说明这次作废，清掉，下次开始会重新打点
        // - 标记完成时保持不变；若从未经过「进行中」则为空，耗时会退回用任务时间
        let started_at = match status {
            TaskStatus::InProgress => Some(task.started_at.clone().unwrap_or_else(|| now.clone())),
            TaskStatus::Todo => None,
            TaskStatus::Completed => task.started_at.clone(),
        };

        // 耗时 = 完成时刻 − 起点。起点优先用真实开始时间，没有才退回任务时间（预定）；
        // 两者都没有（或解析失败）就算不出来，保留原值不覆盖。
        let time_spent = if status == TaskStatus::Completed {
            let origin = started_at.as_deref().or(task.due_date.as_deref());
            compute_time_spent(origin, now_dt).or(task.time_spent)
        } else {
            // 未完成时耗时没有意义，清掉，否则会一直显示上一次的残留值
            None
        };

        self.conn.execute(
            "UPDATE tasks SET status = ?1, completed_at = ?2, started_at = ?3, time_spent = ?4, updated_at = ?5, revision = revision + 1 WHERE id = ?6",
            params![status_str, completed_at, started_at, time_spent, now, task.id],
        )?;
        Ok(())
    }

    pub fn update_task_status(&self, id: &str, status: TaskStatus) -> Result<Task> {
        let tx = crate::storage::agent::ImmediateTx::begin(&self.conn)?;
        let task = self.get_task(id)?;
        self.apply_status_transition_row(&task, status, Utc::now())?;
        tx.commit()?;
        self.get_task(id)
    }

    pub fn update_task_priority(&self, id: &str, priority: u8) -> Result<Task> {
        if priority > 3 {
            return Err(TodoError::ValidationError("Priority must be 0-3".into()));
        }
        let now = Utc::now().to_rfc3339();
        self.conn.execute("UPDATE tasks SET priority = ?1, updated_at = ?2, revision = revision + 1 WHERE id = ?3", params![priority, now, id])?;
        self.get_task(id)
    }

    pub fn update_task_details(
        &self,
        id: &str,
        input: crate::models::task::TaskUpdateInput,
    ) -> Result<Task> {
        let tx = crate::storage::agent::ImmediateTx::begin(&self.conn)?;
        let task = self.get_task(id)?;

        // 乐观并发：调用方带了 expected_revision 就必须与当前值一致。
        if let Some(expected) = input.expected_revision {
            if expected != task.revision {
                return Err(TodoError::StaleRevision(format!(
                    "任务 revision 已从 {} 变为 {}，请刷新后重试",
                    expected, task.revision
                )));
            }
        }

        let now = Utc::now().to_rfc3339();

        let title = input.title.unwrap_or(task.title);
        let title = title.trim();
        if title.is_empty() || title.len() > 500 {
            return Err(TodoError::ValidationError(
                "Title must be 1-500 characters".into(),
            ));
        }

        // 外层 Some = 前端显式传了值（Some(None) 即传了 null，表示清空）；
        // 外层 None = 键没传，保留旧值。
        let description_changed = input.description.is_some();
        let description = match input.description {
            Some(v) => v,
            None => task.description,
        };
        // 本地正文一经写入就明确声明格式（默认 markdown，可显式 plain）；
        // 同步来的 html 只能被本地编辑覆盖为 markdown，不能反向写 html。
        let (content_format, content_hash) = if description_changed {
            let format = match crate::services::content::ContentFormat::parse(
                input.content_format.as_deref(),
            ) {
                crate::services::content::ContentFormat::Html => {
                    return Err(TodoError::ValidationError(
                        "本地更新不接受 html 正文；请先用编辑态转换为 markdown".into(),
                    ))
                }
                crate::services::content::ContentFormat::Plain => "plain",
                _ => "markdown",
            };
            (
                Some(format.to_string()),
                Some(crate::services::content::compute_content_hash(
                    format,
                    description.as_deref(),
                )),
            )
        } else {
            (task.content_format, task.content_hash)
        };
        let attachments = match input.attachments {
            Some(v) => v,
            None => task.attachments,
        };
        let due_date = match input.due_date {
            Some(v) => v,
            None => task.due_date,
        };
        let completed_at = match input.completed_at {
            Some(v) => v,
            None => task.completed_at,
        };
        let started_at = match input.started_at {
            Some(v) => v,
            None => task.started_at,
        };
        let time_spent = match input.time_spent {
            Some(v) => v,
            None => task.time_spent,
        };
        let personal_note = match input.personal_note {
            Some(v) => v,
            None => task.personal_note,
        };
        let assignee = match input.assignee {
            Some(v) => {
                let t = v.trim().to_string();
                if t.is_empty() {
                    "me".to_string()
                } else {
                    t
                }
            }
            None => task.assignee,
        };
        let progress = match input.progress {
            Some(p) => {
                crate::storage::agent::validate_progress(p)?;
                p
            }
            None => task.progress,
        };
        let stage = match input.stage {
            Some(Some(s)) => {
                let t = s.trim().to_string();
                if t.is_empty() {
                    None
                } else {
                    crate::storage::agent::validate_stage(&t)?;
                    Some(t)
                }
            }
            Some(None) => None,
            None => task.stage,
        };
        let external_ref = match input.external_ref {
            Some(Some(r)) => {
                let t = r.trim().to_string();
                if t.is_empty() {
                    None
                } else {
                    Some(t)
                }
            }
            Some(None) => None,
            None => task.external_ref,
        };

        self.conn.execute(
            "UPDATE tasks SET title = ?1, description = ?2, attachments = ?3, due_date = ?4, completed_at = ?5, started_at = ?6, time_spent = ?7, personal_note = ?8, content_format = ?9, content_hash = ?10, assignee = ?11, progress = ?12, stage = ?13, external_ref = ?14, updated_at = ?15, revision = revision + 1 WHERE id = ?16",
            params![title, description, attachments, due_date, completed_at, started_at, time_spent, personal_note, content_format, content_hash, assignee, progress, stage, external_ref, now, id]
        )?;
        tx.commit()?;
        self.get_task(id)
    }

    /// 读取内容服务所需的原始输入（任务正文、格式、远端站点、快照附件元数据）。
    pub fn load_content_source(
        &self,
        task_id: &str,
    ) -> Result<crate::services::content::ContentSource> {
        let (
            description,
            content_format,
            raw_remote_html,
            content_hash,
            last_synced_desc_hash,
            remote_desc_conflict,
            attachments_json,
        ): (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            i32,
            Option<String>,
        ) = self
            .conn
            .query_row(
                "SELECT description, content_format, raw_remote_html, content_hash, last_synced_desc_hash, remote_desc_conflict, attachments FROM tasks WHERE id = ?1",
                params![task_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                },
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    TodoError::NotFound(format!("Task {} not found", task_id))
                }
                _ => e.into(),
            })?;

        let mut site_id = None;
        let mut site_base_url = None;
        let mut remote_id = None;
        let mut remote_files = Vec::new();
        let link: Option<(String, String, String)> = self
            .conn
            .query_row(
                "SELECT site_id, id, remote_id FROM remote_links
                 WHERE local_task_id = ?1 AND availability != 'ignored'
                 ORDER BY updated_at DESC LIMIT 1",
                params![task_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((sid, link_id, rid)) = link {
            if let Ok(site) = self.get_site(&sid) {
                site_base_url = Some(site.base_url.clone());
            }
            site_id = Some(sid);
            remote_id = Some(rid);
            let base_json: Option<String> = self
                .conn
                .query_row(
                    "SELECT base_json FROM remote_snapshots WHERE link_id = ?1",
                    params![link_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(raw) = base_json {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
                    remote_files = crate::services::content::parse_remote_files(&value);
                }
            }
        }

        let cached_files = match site_id.as_deref() {
            Some(sid) => self
                .list_remote_file_cache_for_site(sid)
                .unwrap_or_default(),
            None => Vec::new(),
        };

        Ok(crate::services::content::ContentSource {
            task_id: task_id.to_string(),
            description,
            content_format,
            raw_remote_html,
            content_hash,
            last_synced_desc_hash,
            remote_desc_conflict: remote_desc_conflict != 0,
            attachments_json,
            site_id,
            site_base_url,
            remote_id,
            remote_files,
            cached_files,
        })
    }

    /// 采用远端保真正文：覆盖本地 description 为远端 HTML，并清除冲突标记。
    /// 只有用户/AI 显式调用；同步路径绝不自动覆盖已编辑的本地正文。
    pub fn adopt_remote_description(
        &self,
        task_id: &str,
        expected_revision: Option<i64>,
    ) -> Result<Task> {
        let task = self.get_task(task_id)?;
        if let Some(expected) = expected_revision {
            if expected != task.revision {
                return Err(TodoError::StaleRevision(format!(
                    "任务 revision 已从 {} 变为 {}，请刷新后重试",
                    expected, task.revision
                )));
            }
        }
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT raw_remote_html FROM tasks WHERE id = ?1",
                params![task_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let Some(raw) = raw else {
            return Err(TodoError::Conflict("没有可采用的远端正文".into()));
        };
        let hash = crate::services::content::compute_content_hash("html", Some(raw.as_str()));
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE tasks SET description = ?1, content_format = 'html',
                    content_hash = ?2, last_synced_desc_hash = ?2, remote_desc_conflict = 0,
                    updated_at = ?3, revision = revision + 1
             WHERE id = ?4",
            params![raw, hash, now, task_id],
        )?;
        self.get_task(task_id)
    }

    /// 存量内容元数据回填：只在列仍为 NULL 时执行，可安全重复运行。
    ///
    /// 安全回填口径（绝不把用户已编辑的 Markdown 一刀切成 html）：
    /// 1. 无远端链接的纯本地任务 → markdown（本应用编辑器原生格式）；
    /// 2. 有远端链接且有快照，且当前 description 与快照 desc 完全一致 → html；
    /// 3. 有链接但无快照，或正文已与快照不一致（本地编辑过）→ unknown。
    fn backfill_content_metadata(&mut self) -> Result<()> {
        let rows: Vec<(String, Option<String>, Option<String>)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, description, content_format FROM tasks
                 WHERE content_format IS NULL OR content_hash IS NULL",
            )?;
            let iter = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            iter.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (task_id, description, existing_format) in rows {
            let (format, last_synced) = match existing_format {
                Some(format) => (format, None),
                None => self.classify_legacy_content_format(&task_id, description.as_deref())?,
            };
            let hash =
                crate::services::content::compute_content_hash(&format, description.as_deref());
            self.conn.execute(
                "UPDATE tasks SET content_format = ?1, content_hash = ?2,
                        last_synced_desc_hash = COALESCE(last_synced_desc_hash, ?3)
                 WHERE id = ?4",
                params![format, hash, last_synced, task_id],
            )?;
        }
        Ok(())
    }

    fn classify_legacy_content_format(
        &self,
        task_id: &str,
        description: Option<&str>,
    ) -> Result<(String, Option<String>)> {
        let link_id: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM remote_links
                 WHERE local_task_id = ?1 AND availability != 'ignored'
                 ORDER BY updated_at DESC LIMIT 1",
                params![task_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(link_id) = link_id else {
            return Ok(("markdown".into(), None));
        };
        let base_json: Option<String> = self
            .conn
            .query_row(
                "SELECT base_json FROM remote_snapshots WHERE link_id = ?1",
                params![link_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = base_json else {
            return Ok(("unknown".into(), None));
        };
        let value: serde_json::Value =
            serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
        let remote_desc = value.get("desc").and_then(|v| v.as_str());
        if remote_desc == description {
            let hash = crate::services::content::compute_content_hash("html", description);
            Ok(("html".into(), Some(hash)))
        } else {
            // 即使当前正文已不是远端原文，也记录快照里的远端正文指纹，
            // 供后续同步判断“远端是否又变了”，避免把历史正文误判成冲突。
            let hash = crate::services::content::compute_content_hash("html", remote_desc);
            Ok(("unknown".into(), Some(hash)))
        }
    }

    /// 为任务填充派生 Markdown。仅 html/unknown 需要转换；
    /// markdown/plain 前端直接使用 description，避免重复载荷。
    pub(crate) fn hydrate_content_markdown(&self, tasks: &mut [Task]) {
        for task in tasks.iter_mut() {
            let format =
                crate::services::content::ContentFormat::parse(task.content_format.as_deref());
            if !matches!(
                format,
                crate::services::content::ContentFormat::Html
                    | crate::services::content::ContentFormat::Unknown
            ) {
                continue;
            }
            let Some(description) = task.description.as_deref() else {
                continue;
            };
            let site_id = task.remote.as_ref().map(|r| r.site_id.as_str());
            let markdown = crate::services::content::normalized_markdown(
                task.content_format.as_deref(),
                Some(description),
                site_id,
                None,
            );
            if markdown != description {
                task.description_markdown = Some(markdown);
            }
        }
    }

    pub fn move_task(&self, id: &str, project_id: &str) -> Result<Task> {
        let proj = self.get_project(project_id)?;
        if proj.is_archived {
            return Err(TodoError::ValidationError(
                "Cannot move task to archived project".into(),
            ));
        }
        let now = Utc::now().to_rfc3339();
        self.conn.execute("UPDATE tasks SET project_id = ?1, updated_at = ?2, revision = revision + 1 WHERE id = ?3", params![project_id, now, id])?;
        // 子任务跟着主任务走，否则会留在旧项目里变成孤儿
        self.conn.execute(
            "UPDATE tasks SET project_id = ?1, updated_at = ?2, revision = revision + 1 WHERE parent_id = ?3",
            params![project_id, now, id],
        )?;
        self.get_task(id)
    }

    /// 删除任务。
    ///
    /// - **子任务**：直接硬删除。回收站只展示顶层任务，软删除的子任务既看不见
    ///   也恢复不了，等于丢数据，所以子任务删除即永久删除。
    /// - **顶层任务**：软删除进回收站，并连带把它的子任务一起软删除；
    ///   恢复时再连带恢复。
    pub fn delete_task(&self, id: &str) -> Result<Task> {
        let task = self.get_task(id)?;
        let now = Utc::now().to_rfc3339();

        if task.parent_id.is_some() {
            self.conn
                .execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
            return Ok(task);
        }

        self.conn.execute(
            "UPDATE tasks SET deleted_at = ?1, updated_at = ?2 WHERE id = ?3",
            params![now, now, id],
        )?;
        self.conn.execute(
            "UPDATE tasks SET deleted_at = ?1, updated_at = ?2 WHERE parent_id = ?3 AND deleted_at IS NULL",
            params![now, now, id],
        )?;
        self.get_task(id)
    }

    pub fn restore_task(&self, id: &str) -> Result<Task> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE tasks SET deleted_at = NULL, updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )?;
        // 主任务恢复时，它的子任务也一起回来
        self.conn.execute(
            "UPDATE tasks SET deleted_at = NULL, updated_at = ?1 WHERE parent_id = ?2 AND deleted_at IS NOT NULL",
            params![now, id],
        )?;
        self.get_task(id)
    }

    pub fn list_tasks(&self, query: TaskQuery) -> Result<TaskPage> {
        // 列表只取摘要列：附件是 base64 大字段，详情抽屉按需再取。
        let include_deleted = query.include_deleted.unwrap_or(false);
        let deleted_cond = if include_deleted {
            "1=1"
        } else {
            "deleted_at IS NULL"
        };
        let mut sql = format!(
            "SELECT {} FROM tasks WHERE {} AND {}",
            TASK_COLUMNS_WITHOUT_ATTACHMENTS, deleted_cond, TOP_LEVEL_FILTER
        );
        let mut count_sql = format!(
            "SELECT COUNT(*) FROM tasks WHERE {} AND {}",
            deleted_cond, TOP_LEVEL_FILTER
        );

        let only_completed = query
            .statuses
            .as_ref()
            .map(|s| s.len() == 1 && s[0] == TaskStatus::Completed)
            .unwrap_or(false);
        let has_completed_bound = query
            .completed_from
            .as_deref()
            .map(|v| !v.is_empty())
            .unwrap_or(false)
            || query
                .completed_to
                .as_deref()
                .map(|v| !v.is_empty())
                .unwrap_or(false);
        if only_completed || has_completed_bound {
            // 默认完成口径：已映射且远端取消/关闭取消/未知终结的任务不计入完成。
            let cond = " AND NOT EXISTS (SELECT 1 FROM remote_links rl_c WHERE rl_c.local_task_id = tasks.id AND rl_c.availability != 'ignored' AND rl_c.remote_state IN ('cancelled','closed_cancel','unknown'))";
            sql.push_str(cond);
            count_sql.push_str(cond);
        }

        if let Some(pid) = query.project_id {
            let p = format!("'{}'", pid);
            sql.push_str(&format!(" AND project_id = {}", p));
            count_sql.push_str(&format!(" AND project_id = {}", p));
        }

        if let Some(statuses) = query.statuses {
            if !statuses.is_empty() {
                let status_list = statuses
                    .iter()
                    .map(|s| format!("'{}'", s.to_string()))
                    .collect::<Vec<_>>()
                    .join(",");
                sql.push_str(&format!(" AND status IN ({})", status_list));
                count_sql.push_str(&format!(" AND status IN ({})", status_list));
            }
        }

        // 创建时间范围过滤（RFC3339 字符串可直接做字典序比较）
        if let Some(from) = query.created_from {
            if !from.is_empty() {
                let cond = format!(" AND created_at >= '{}'", from.replace('\'', "''"));
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }

        if let Some(to) = query.created_to {
            if !to.is_empty() {
                let cond = format!(" AND created_at <= '{}'", to.replace('\'', "''"));
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }

        // 完成时间范围过滤。completed_at 可空，NULL 参与比较结果为 NULL，
        // 因此按完成时间筛选时会自然排除掉尚未完成的任务。
        if let Some(from) = query.completed_from {
            if !from.is_empty() {
                let cond = format!(" AND completed_at >= '{}'", from.replace('\'', "''"));
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }

        if let Some(to) = query.completed_to {
            if !to.is_empty() {
                let cond = format!(" AND completed_at <= '{}'", to.replace('\'', "''"));
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }

        // 标题关键字过滤（与回收站列表共用同一实现）
        push_keyword_filter(&mut sql, &mut count_sql, query.keyword);

        // 站点 / 远端状态过滤：走 EXISTS，避免 JOIN 造成重复行。
        if let Some(site_id) = query.site_id.as_deref() {
            if !site_id.trim().is_empty() {
                let sid = site_id.trim().replace('\'', "''");
                let cond = format!(
                    " AND EXISTS (SELECT 1 FROM remote_links rl WHERE rl.local_task_id = tasks.id AND rl.site_id = '{}')",
                    sid
                );
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }
        if let Some(state) = query.remote_state.as_deref() {
            if !state.trim().is_empty() {
                let st = state.trim().replace('\'', "''");
                let cond = format!(
                    " AND EXISTS (SELECT 1 FROM remote_links rl2 WHERE rl2.local_task_id = tasks.id AND rl2.remote_state = '{}')",
                    st
                );
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }
        if let Some(assignee) = query.assignee.as_deref() {
            if !assignee.trim().is_empty() {
                let a = assignee.trim().replace('\'', "''");
                let cond = format!(" AND assignee = '{}'", a);
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }
        if let Some(stage) = query.stage.as_deref() {
            if !stage.trim().is_empty() {
                let st = stage.trim().replace('\'', "''");
                let cond = format!(" AND stage = '{}'", st);
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }
        if let Some(source) = query.source.as_deref() {
            if !source.trim().is_empty() {
                let src = source.trim().replace('\'', "''");
                let cond = format!(" AND source = '{}'", src);
                sql.push_str(&cond);
                count_sql.push_str(&cond);
            }
        }

        // 排序：指定了时间字段就按它排，否则用默认排序（未完成优先 + 优先级 + 录入时间）。
        // 列名走白名单，绝不拼接原始输入。
        let sort_col = match query.sort_by.as_deref() {
            Some("completed_at") => Some("completed_at"),
            Some("started_at") => Some("started_at"),
            Some("created_at") => Some("created_at"),
            Some("due_date") => Some("due_date"),
            _ => None,
        };

        match sort_col {
            Some(col) => {
                let dir = if query.sort_desc.unwrap_or(true) {
                    "DESC"
                } else {
                    "ASC"
                };
                // 该字段为 NULL 的一律沉底，避免没填时间的任务占满列表顶部；
                // 末尾用 created_at + id 兜底，保证同值时顺序稳定，分页游标可复核。
                sql.push_str(&format!(
                    " ORDER BY ({} IS NULL) ASC, {} {}, created_at DESC, id DESC",
                    col, col, dir
                ));
            }
            None => {
                sql.push_str(" ORDER BY CASE WHEN status = 'completed' THEN 1 ELSE 0 END ASC, priority DESC, sort_order ASC, created_at DESC, id DESC");
            }
        }

        let page = query.page.unwrap_or(1).max(1);
        let page_size = query.page_size.unwrap_or(100).min(200);
        let offset = (page - 1) * page_size;

        sql.push_str(&format!(" LIMIT {} OFFSET {}", page_size, offset));

        let total: u64 = self.conn.query_row(&count_sql, [], |row| row.get(0))?;

        let mut stmt = self.conn.prepare(&sql)?;
        let iter = stmt.query_map([], Self::map_task)?;

        let mut items = Vec::new();
        for task in iter {
            items.push(task?);
        }
        self.attach_remote_info(&mut items);
        self.hydrate_content_markdown(&mut items);

        Ok(TaskPage {
            items,
            total,
            page,
            page_size,
        })
    }

    /// 列出子任务。
    ///
    /// `parent_id` 传 None 时返回**所有**未删除的子任务 —— 前端一次性取回后
    /// 在本地按主任务分组，避免每张卡片各查一次库；传了 id 则只返回该主任务
    /// 的子任务。
    ///
    /// 排序按录入时间正序（同一时刻再按标题兜底），保证展示顺序稳定。
    pub fn list_subtasks(&self, parent_id: Option<&str>) -> Result<Vec<Task>> {
        let mut sql = format!(
            "SELECT {} FROM tasks WHERE parent_id IS NOT NULL AND deleted_at IS NULL",
            TASK_COLUMNS
        );

        let mut binds: Vec<String> = Vec::new();
        if let Some(pid) = parent_id {
            sql.push_str(" AND parent_id = ?");
            binds.push(pid.to_string());
        }
        sql.push_str(" ORDER BY created_at ASC, title ASC");

        let mut stmt = self.conn.prepare(&sql)?;
        let iter = stmt.query_map(rusqlite::params_from_iter(binds.iter()), Self::map_task)?;

        let mut items = Vec::new();
        for task in iter {
            items.push(task?);
        }
        self.hydrate_content_markdown(&mut items);
        Ok(items)
    }

    pub fn get_task_counts(&self) -> Result<TaskCountsSummary> {
        let inbox_id = self.get_default_project_id()?;

        let mut stmt = self.conn.prepare(
            "SELECT project_id, COUNT(*) FROM tasks WHERE deleted_at IS NULL AND status != 'completed' AND parent_id IS NULL GROUP BY project_id"
        )?;

        let iter = stmt.query_map([], |row| {
            let pid: String = row.get(0)?;
            let count: u64 = row.get(1)?;
            Ok((pid, count))
        })?;

        let mut projects = std::collections::HashMap::new();
        let mut inbox = 0;

        for row in iter {
            let (pid, count) = row?;
            inbox += count;
            if pid != inbox_id {
                projects.insert(pid, count);
            }
        }

        let completed: u64 = self.conn.query_row(
            "SELECT COUNT(*) FROM tasks
             WHERE deleted_at IS NULL AND status = 'completed' AND parent_id IS NULL
               AND NOT EXISTS (
                 SELECT 1 FROM remote_links rl
                 WHERE rl.local_task_id = tasks.id AND rl.availability != 'ignored'
                   AND rl.remote_state IN ('cancelled','closed_cancel','unknown')
               )",
            [],
            |row| row.get(0),
        )?;

        Ok(TaskCountsSummary {
            inbox,
            projects,
            completed,
        })
    }

    /// 日历视图数据：按**本地时区**的自然日聚合。
    ///
    /// 一次算出「当天完成数 / 当天创建数 / 当天完成任务的耗时合计」，
    /// 并附带每天的若干条任务摘要供日历格内缩略展示 —— 因此前端切换统计口径
    /// 或渲染格子内容都无需再次请求。
    ///
    /// `from` / `to` 为本地日期字符串（`YYYY-MM-DD`，闭区间）。
    /// 日期换算交给 SQLite 的 `localtime` 修饰符，避免在应用层重复处理时区——
    /// `completed_at` / `created_at` 存的是 UTC（`+00:00`），直接按字符串截取日期会跨零点分错天。
    pub fn get_daily_activity(&self, from: &str, to: &str) -> Result<Vec<DailyActivity>> {
        let mut stmt = self.conn.prepare(
            "SELECT d, kind, title, project_id, minutes FROM (
                 SELECT date(completed_at, 'localtime') AS d,
                        'completed' AS kind,
                        title,
                        project_id,
                        completed_at AS ts,
                        COALESCE(time_spent, 0) AS minutes
                 FROM tasks
                 WHERE deleted_at IS NULL
                   AND parent_id IS NULL
                   AND completed_at IS NOT NULL
                   AND date(completed_at, 'localtime') BETWEEN ?1 AND ?2
                   AND NOT EXISTS (
                     SELECT 1 FROM remote_links rl
                     WHERE rl.local_task_id = tasks.id AND rl.availability != 'ignored'
                       AND rl.remote_state IN ('cancelled','closed_cancel','unknown')
                   )
                 UNION ALL
                 SELECT date(created_at, 'localtime') AS d,
                        'created' AS kind,
                        title,
                        project_id,
                        created_at AS ts,
                        0 AS minutes
                 FROM tasks
                 WHERE deleted_at IS NULL
                   AND parent_id IS NULL
                   AND date(created_at, 'localtime') BETWEEN ?1 AND ?2
             )
             ORDER BY d ASC, ts ASC",
        )?;

        let rows = stmt.query_map(params![from, to], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;

        // BTreeMap 保证返回结果按日期升序
        let mut map: std::collections::BTreeMap<String, DailyActivity> =
            std::collections::BTreeMap::new();

        for row in rows {
            let (date, kind, title, project_id, minutes) = row?;
            let entry = map.entry(date.clone()).or_insert_with(|| DailyActivity {
                date,
                completed_count: 0,
                created_count: 0,
                completed_minutes: 0,
                completed_items: Vec::new(),
                created_items: Vec::new(),
            });

            if kind == "completed" {
                entry.completed_count += 1;
                entry.completed_minutes += minutes;
                if entry.completed_items.len() < CALENDAR_ITEMS_PER_DAY {
                    entry
                        .completed_items
                        .push(ActivityItem { title, project_id });
                }
            } else {
                entry.created_count += 1;
                if entry.created_items.len() < CALENDAR_ITEMS_PER_DAY {
                    entry.created_items.push(ActivityItem { title, project_id });
                }
            }
        }

        Ok(map.into_values().collect())
    }

    // ---------- 回收站 ----------

    /// 回收站列表：只含已软删除的任务，按删除时间倒序，支持标题关键字。
    ///
    /// 刻意把 `attachments` 取成 NULL —— 附件是粘贴图片的 base64，单条可能几百 KB，
    /// 回收站列表不展示图片，没必要把它拖出来。
    ///
    /// `page_size` 传 0 表示不分页、全量返回（回收站行很轻，前端全选/计数都以
    /// 可见列表为准，截断会让「共 N 条」与实际操作范围对不上）。
    pub fn list_deleted_tasks(
        &self,
        keyword: Option<String>,
        page: u32,
        page_size: u32,
    ) -> Result<TaskPage> {
        let mut sql = format!(
            "SELECT {} FROM tasks WHERE deleted_at IS NOT NULL AND {}",
            TASK_COLUMNS_WITHOUT_ATTACHMENTS, TOP_LEVEL_FILTER
        );
        let mut count_sql = format!(
            "SELECT COUNT(*) FROM tasks WHERE deleted_at IS NOT NULL AND {}",
            TOP_LEVEL_FILTER
        );

        push_keyword_filter(&mut sql, &mut count_sql, keyword);

        sql.push_str(" ORDER BY deleted_at DESC");

        if page_size > 0 {
            let page = page.max(1);
            let page_size = page_size.clamp(1, 200);
            let offset = (page - 1) * page_size;
            sql.push_str(&format!(" LIMIT {} OFFSET {}", page_size, offset));
        }

        let total: u64 = self.conn.query_row(&count_sql, [], |row| row.get(0))?;

        let mut stmt = self.conn.prepare(&sql)?;
        let iter = stmt.query_map([], Self::map_task)?;
        let mut items = Vec::new();
        for task in iter {
            items.push(task?);
        }

        Ok(TaskPage {
            items,
            total,
            page,
            page_size,
        })
    }

    /// 彻底删除单条任务。
    ///
    /// 条件里带 `deleted_at IS NOT NULL`：只允许清理回收站里的任务，
    /// 防止绕过软删除直接把在用数据抹掉。
    pub fn purge_task(&self, id: &str) -> Result<()> {
        // 永久清理前把远端链接标成 ignored：同步再看到这个远端 ID 时不复活本地任务。
        // 先确认任务确实在回收站里，避免对在用任务产生任何副作用。
        let in_trash: Option<i64> = self
            .conn
            .query_row(
                "SELECT CASE WHEN deleted_at IS NOT NULL THEN 1 ELSE 0 END FROM tasks WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        if in_trash != Some(1) {
            return Err(TodoError::NotFound(format!(
                "Task {} not found in trash",
                id
            )));
        }
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE remote_links SET availability = 'ignored', ignored_at = ?1, updated_at = ?1 WHERE local_task_id = ?2",
            params![now, id],
        )?;
        let affected = self.conn.execute(
            "DELETE FROM tasks WHERE id = ?1 AND deleted_at IS NOT NULL",
            params![id],
        )?;
        if affected == 0 {
            return Err(TodoError::NotFound(format!(
                "Task {} not found in trash",
                id
            )));
        }
        Ok(())
    }

    /// 清空回收站，返回删除条数
    pub fn purge_deleted_tasks(&self) -> Result<u64> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE remote_links SET availability = 'ignored', ignored_at = ?1, updated_at = ?1
             WHERE local_task_id IN (SELECT id FROM tasks WHERE deleted_at IS NOT NULL)",
            params![now],
        )?;
        let affected = self
            .conn
            .execute("DELETE FROM tasks WHERE deleted_at IS NOT NULL", [])?;
        Ok(affected as u64)
    }

    /// 清理超过保留期的回收站任务，返回删除条数。
    /// `retention_days <= 0` 表示永久保留，不清理。
    pub fn purge_expired_deleted_tasks(&self, retention_days: i64) -> Result<u64> {
        if retention_days <= 0 {
            return Ok(0);
        }
        let cutoff = (Utc::now() - Duration::days(retention_days)).to_rfc3339();
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE remote_links SET availability = 'ignored', ignored_at = ?1, updated_at = ?1
             WHERE local_task_id IN (SELECT id FROM tasks WHERE deleted_at IS NOT NULL AND deleted_at < ?2)",
            params![now, cutoff],
        )?;
        let affected = self.conn.execute(
            "DELETE FROM tasks WHERE deleted_at IS NOT NULL AND deleted_at < ?1",
            params![cutoff],
        )?;
        Ok(affected as u64)
    }

    // ---------- 统计 ----------

    /// 统计页概览：存量计数 + 未完成任务的项目 / 优先级分布
    pub fn get_task_stats(&self) -> Result<TaskStats> {
        let mut todo = 0u64;
        let mut in_progress = 0u64;
        let mut completed = 0u64;

        let mut stmt = self.conn.prepare(
            "SELECT status, COUNT(*) FROM tasks
             WHERE deleted_at IS NULL AND parent_id IS NULL
               AND (status != 'completed' OR NOT EXISTS (
                 SELECT 1 FROM remote_links rl
                 WHERE rl.local_task_id = tasks.id AND rl.availability != 'ignored'
                   AND rl.remote_state IN ('cancelled','closed_cancel','unknown')
               ))
             GROUP BY status",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, u64>(1)?))
        })?;
        for row in iter {
            let (status, count) = row?;
            match status.as_str() {
                "todo" => todo = count,
                "in_progress" => in_progress = count,
                "completed" => completed = count,
                _ => {}
            }
        }

        // 未完成任务按项目分布：用 LEFT JOIN 一次把项目名与颜色带出来
        let mut stmt = self.conn.prepare(
            "SELECT p.id, p.name, p.color, COUNT(t.id) AS cnt
             FROM projects p
             LEFT JOIN tasks t
               ON t.project_id = p.id AND t.deleted_at IS NULL AND t.status != 'completed'
                  AND t.parent_id IS NULL
             WHERE p.is_archived = 0
             GROUP BY p.id, p.name, p.color
             HAVING cnt > 0
             ORDER BY cnt DESC, p.sort_order ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok(BreakdownBucket {
                key: row.get(0)?,
                label: row.get(1)?,
                color: Some(row.get(2)?),
                count: row.get(3)?,
            })
        })?;
        let mut by_project = Vec::new();
        for row in iter {
            by_project.push(row?);
        }

        // 未完成任务按优先级分布
        let mut stmt = self.conn.prepare(
            "SELECT priority, COUNT(*) FROM tasks
             WHERE deleted_at IS NULL AND status != 'completed' AND parent_id IS NULL
             GROUP BY priority ORDER BY priority DESC",
        )?;
        let iter = stmt.query_map([], |row| Ok((row.get::<_, u8>(0)?, row.get::<_, u64>(1)?)))?;
        let mut by_priority = Vec::new();
        for row in iter {
            let (priority, count) = row?;
            let label = match priority {
                3 => "高",
                2 => "中",
                1 => "低",
                _ => "无",
            };
            by_priority.push(BreakdownBucket {
                key: priority.to_string(),
                label: label.to_string(),
                color: None,
                count,
            });
        }

        Ok(TaskStats {
            todo,
            in_progress,
            completed,
            by_project,
            by_priority,
        })
    }

    /// 当前数据库的 schema 版本（设置页展示用）
    pub fn schema_version(&self) -> Result<i32> {
        let v: i32 = self.conn.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;
        Ok(v)
    }

    // ---------- 密码记录 ----------

    /// 按 id 取一条密码记录；不存在返回 NotFound。
    pub fn get_password(&self, id: &str) -> Result<PasswordEntry> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {} FROM password_entries WHERE id = ?1",
                    PASSWORD_COLUMNS
                ),
                params![id],
                Self::map_password,
            )
            .map_err(|e| match e {
                rusqlite::Error::QueryReturnedNoRows => {
                    TodoError::NotFound(format!("Password entry {} not found", id))
                }
                _ => e.into(),
            })
    }

    /// 列出密码记录。
    ///
    /// - 关键字模糊匹配 name / username / category / note / url，
    ///   **刻意不搜 password** —— 免得密码内容被暴露在搜索框里。
    /// - 分类为 `Some("")` 时只看未分类（category 为 NULL 或空串）。
    /// - 排序固定为「最近编辑的在前」。
    pub fn list_passwords(&self, query: PasswordQuery) -> Result<PasswordPage> {
        let mut sql = format!(
            "SELECT {} FROM password_entries WHERE 1 = 1",
            PASSWORD_COLUMNS
        );
        let mut count_sql = "SELECT COUNT(*) FROM password_entries WHERE 1 = 1".to_string();

        // 参数按出现顺序绑定；sql 与 count_sql 的占位符顺序完全一致，
        // 所以两者可以用同一组参数。
        let mut binds: Vec<String> = Vec::new();

        if let Some(kw) = query.keyword.as_deref().map(str::trim) {
            if !kw.is_empty() {
                sql.push_str(
                    " AND (name LIKE ? OR username LIKE ? OR category LIKE ? OR note LIKE ? OR url LIKE ?)",
                );
                count_sql.push_str(
                    " AND (name LIKE ? OR username LIKE ? OR category LIKE ? OR note LIKE ? OR url LIKE ?)",
                );
                // LIKE 的通配符由用户输入拼成，两条语句各用 5 个占位符
                let pattern = format!("%{}%", kw);
                for _ in 0..5 {
                    binds.push(pattern.clone());
                }
            }
        }

        match query.category.as_deref().map(str::trim) {
            // 空串 = 未分类
            Some(c) if c.is_empty() => {
                sql.push_str(" AND (category IS NULL OR category = '')");
                count_sql.push_str(" AND (category IS NULL OR category = '')");
            }
            Some(c) => {
                sql.push_str(" AND category = ?");
                count_sql.push_str(" AND category = ?");
                binds.push(c.to_string());
            }
            None => {}
        }

        // updated_at / created_at 都由 Rust 用同一格式写入，字典序比较安全
        sql.push_str(" ORDER BY updated_at DESC, created_at DESC");

        let page = query.page.unwrap_or(1).max(1);
        let page_size = query.page_size.unwrap_or(100).min(200);
        let offset = (page - 1) * page_size;
        sql.push_str(&format!(" LIMIT {} OFFSET {}", page_size, offset));

        let total: u64 = self.conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(binds.iter()),
            |row| row.get(0),
        )?;

        let mut stmt = self.conn.prepare(&sql)?;
        let iter = stmt.query_map(rusqlite::params_from_iter(binds.iter()), Self::map_password)?;

        let mut items = Vec::new();
        for entry in iter {
            items.push(entry?);
        }

        Ok(PasswordPage {
            items,
            total,
            page,
            page_size,
        })
    }

    /// 新建一条密码记录。
    pub fn create_password(&self, input: CreatePasswordInput) -> Result<PasswordEntry> {
        let name = normalize_password_name(&input.name)?;
        let password = normalize_password_secret(&input.password)?;
        let username = normalize_optional_text(input.username, PASSWORD_NAME_MAX, "账号")?;
        let category = normalize_optional_text(input.category, PASSWORD_CATEGORY_MAX, "分类")?;
        let note = normalize_optional_note(input.note);
        let url = normalize_optional_text(input.url, PASSWORD_URL_MAX, "地址")?;

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();

        self.conn.execute(
            "INSERT INTO password_entries (id, name, username, password, category, note, url, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, name, username, password, category, note, url, now, now],
        )?;

        self.get_password(&id)
    }

    /// 更新一条密码记录。
    ///
    /// `name` / `password`：键不传 = 不修改。`username` / `category` / `note` / `url`：
    /// 键不传 = 不修改，显式 null = 清空，传值 = 写入。
    pub fn update_password(&self, id: &str, input: UpdatePasswordInput) -> Result<PasswordEntry> {
        let existing = self.get_password(id)?;

        let name = match input.name {
            Some(v) => normalize_password_name(&v)?,
            None => existing.name,
        };
        let password = match input.password {
            Some(v) => normalize_password_secret(&v)?,
            None => existing.password,
        };

        // 外层 Some = 前端显式传了值（Some(None) 即传了 null，表示清空）；
        // 外层 None = 键没传，保留旧值。
        let username = match input.username {
            Some(v) => normalize_optional_text(v, PASSWORD_NAME_MAX, "账号")?,
            None => existing.username,
        };
        let category = match input.category {
            Some(v) => normalize_optional_text(v, PASSWORD_CATEGORY_MAX, "分类")?,
            None => existing.category,
        };
        let note = match input.note {
            Some(v) => normalize_optional_note(v),
            None => existing.note,
        };
        let url = match input.url {
            Some(v) => normalize_optional_text(v, PASSWORD_URL_MAX, "地址")?,
            None => existing.url,
        };

        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "UPDATE password_entries
             SET name = ?1, username = ?2, password = ?3, category = ?4, note = ?5, url = ?6, updated_at = ?7
             WHERE id = ?8",
            params![name, username, password, category, note, url, now, id],
        )?;

        self.get_password(id)
    }

    /// 硬删除一条密码记录（不可恢复，不进任务回收站）。
    pub fn delete_password(&self, id: &str) -> Result<()> {
        // 先确认存在，不存在时返回 NotFound 而不是静默成功
        self.get_password(id)?;
        self.conn
            .execute("DELETE FROM password_entries WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 分类聚合：返回所有已用分类及其记录数（按分类名升序）。
    ///
    /// 分类是自由文本，没有独立的分类表；筛选器的数据就来自这里。
    pub fn list_password_categories(&self) -> Result<Vec<PasswordCategory>> {
        let mut stmt = self.conn.prepare(
            "SELECT category, COUNT(*) FROM password_entries
             WHERE category IS NOT NULL AND TRIM(category) != ''
             GROUP BY category ORDER BY category ASC",
        )?;

        let iter = stmt.query_map([], |row| {
            Ok(PasswordCategory {
                category: row.get(0)?,
                count: row.get(1)?,
            })
        })?;

        let mut items = Vec::new();
        for item in iter {
            items.push(item?);
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::task::TaskUpdateInput;
    use chrono::{Duration, Utc};

    fn at(iso: &str) -> chrono::DateTime<Utc> {
        chrono::DateTime::parse_from_rfc3339(iso)
            .unwrap()
            .with_timezone(&Utc)
    }

    /// 建一个临时库（会跑真实迁移与默认项目初始化），返回库与文件路径
    fn temp_db(tag: &str) -> (Database, std::path::PathBuf) {
        let mut path = std::env::temp_dir();
        path.push(format!("lizl_test_{}_{}.db", tag, Uuid::new_v4()));
        let db = Database::new(&path).expect("failed to create temp db");
        (db, path)
    }

    /// WAL 模式会额外产生 -wal / -shm，一并清掉
    fn cleanup(path: &std::path::Path) {
        for suffix in ["", "-wal", "-shm"] {
            let mut p = path.as_os_str().to_os_string();
            p.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(p));
        }
    }

    // ---------- 耗时计算 ----------

    #[test]
    fn computes_minutes_between_due_and_completion() {
        let done = at("2026-09-11T02:00:00+00:00");
        assert_eq!(
            compute_time_spent(Some("2026-09-11T00:30:00+00:00"), done),
            Some(90)
        );
    }

    #[test]
    fn rounds_to_nearest_minute() {
        let done = at("2026-09-11T02:00:00+00:00");
        // 10 秒 → 0 分钟；31 秒 → 1 分钟
        assert_eq!(
            compute_time_spent(Some("2026-09-11T01:59:50+00:00"), done),
            Some(0)
        );
        assert_eq!(
            compute_time_spent(Some("2026-09-11T01:59:29+00:00"), done),
            Some(1)
        );
    }

    #[test]
    fn clamps_negative_to_zero() {
        let done = at("2026-09-11T02:00:00+00:00");
        // 预定时间在完成之后，提前完成不应产生负耗时
        assert_eq!(
            compute_time_spent(Some("2026-09-11T05:00:00+00:00"), done),
            Some(0)
        );
    }

    #[test]
    fn returns_none_without_usable_due_date() {
        let done = at("2026-09-11T02:00:00+00:00");
        assert_eq!(compute_time_spent(None, done), None);
        assert_eq!(compute_time_spent(Some(""), done), None);
        assert_eq!(compute_time_spent(Some("不是时间"), done), None);
    }

    /// 库里存在两种时间戳写法，都必须能解析
    #[test]
    fn parses_both_timestamp_formats_found_in_db() {
        let done = at("2026-09-11T02:00:00+00:00");
        // Rust 侧 Utc::now().to_rfc3339()：纳秒精度 + +00:00
        assert_eq!(
            compute_time_spent(Some("2026-09-11T01:00:00.612607200+00:00"), done),
            Some(60)
        );
        // 前端 new Date().toISOString() 回写：毫秒精度 + Z
        assert_eq!(
            compute_time_spent(Some("2026-09-11T01:00:00.000Z"), done),
            Some(60)
        );
    }

    #[test]
    fn handles_long_span() {
        let done = Utc::now();
        let due = done - Duration::days(1) - Duration::minutes(30);
        assert_eq!(
            compute_time_spent(Some(&due.to_rfc3339()), done),
            Some(24 * 60 + 30)
        );
    }

    // ---------- 状态切换时的耗时落库 ----------

    /// 回归测试：走界面上的圆圈（未开始 → 进行中 → 已完成）时，
    /// 耗时应按「实际开始时间 → 完成时间」计算，不依赖用户手填的任务时间。
    #[test]
    fn completing_after_in_progress_uses_started_at() {
        let (db, path) = temp_db("started_at");
        let task = db
            .create_task(CreateTaskInput {
                title: "回归：按开始时间算耗时".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("create task");

        // 点一下 → 进行中，应打上开始时间
        let started = db
            .update_task_status(&task.id, TaskStatus::InProgress)
            .expect("start task");
        assert!(started.started_at.is_some(), "进入进行中时应记录开始时间");

        // 把开始时间挪到 90 分钟前，模拟真的做了一段时间
        // （测试模块与 db.rs 同模块，可以直接访问 conn）
        let back = (Utc::now() - Duration::minutes(90)).to_rfc3339();
        db.conn
            .execute(
                "UPDATE tasks SET started_at = ?1 WHERE id = ?2",
                params![back, &task.id],
            )
            .expect("backdate started_at");

        // 再点一下 → 已完成
        let done = db
            .update_task_status(&task.id, TaskStatus::Completed)
            .expect("complete task");
        assert!(done.completed_at.is_some(), "完成时间应被写入");
        let spent = done.time_spent.expect("应从开始时间算出耗时");
        assert!((89..=91).contains(&spent), "期望约 90 分钟，实际 {spent}");

        // 退回待办：开始时间、完成时间与耗时都应清空
        let reset = db
            .update_task_status(&task.id, TaskStatus::Todo)
            .expect("reset task");
        assert_eq!(reset.started_at, None, "退回待办应清掉开始时间");
        assert_eq!(reset.completed_at, None);
        assert_eq!(reset.time_spent, None);

        drop(db);
        cleanup(&path);
    }

    /// 从未经过「进行中」时，起点退回「任务时间（预定）」
    #[test]
    fn completing_without_started_at_falls_back_to_due_date() {
        let (db, path) = temp_db("status_time");
        let task = db
            .create_task(CreateTaskInput {
                title: "回归：状态按钮算耗时".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("create task");

        let due = Utc::now() - Duration::minutes(90);
        db.update_task_details(
            &task.id,
            TaskUpdateInput {
                title: None,
                description: None,
                attachments: None,
                due_date: Some(Some(due.to_rfc3339())),
                completed_at: None,
                started_at: None,
                time_spent: None,
                ..Default::default()
            },
        )
        .expect("set due date");

        let done = db
            .update_task_status(&task.id, TaskStatus::Completed)
            .expect("complete task");

        assert!(done.completed_at.is_some(), "完成时间应被写入");
        assert!(done.started_at.is_none(), "没经过进行中就不该有开始时间");
        let spent = done.time_spent.expect("应退回用任务时间算出耗时");
        assert!((89..=91).contains(&spent), "期望约 90 分钟，实际 {spent}");

        // 取消完成后，耗时与完成时间都应被清掉，避免未完成任务显示残留值
        let reopened = db
            .update_task_status(&task.id, TaskStatus::Todo)
            .expect("reopen task");
        assert_eq!(reopened.completed_at, None);
        assert_eq!(reopened.time_spent, None);

        drop(db);
        cleanup(&path);
    }

    /// 手动修正开始时间应能落库
    #[test]
    fn started_at_can_be_corrected_manually() {
        let (db, path) = temp_db("started_manual");
        let task = db
            .create_task(CreateTaskInput {
                title: "手动修正开始时间".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("create task");

        let manual = (Utc::now() - Duration::minutes(45)).to_rfc3339();
        let updated = db
            .update_task_details(
                &task.id,
                TaskUpdateInput {
                    title: None,
                    description: None,
                    attachments: None,
                    due_date: None,
                    completed_at: None,
                    started_at: Some(Some(manual.clone())),
                    time_spent: None,
                    ..Default::default()
                },
            )
            .expect("correct started_at");
        assert_eq!(updated.started_at.as_deref(), Some(manual.as_str()));

        drop(db);
        cleanup(&path);
    }

    /// 显式传 null（Some(None)）应清空字段；键不传（None）应保留旧值。
    /// 前端清空时间输入框时发的就是 null，若把 null 当成「不修改」，
    /// 任务时间/开始时间/完成时间一旦设上就永远清不掉。
    #[test]
    fn update_task_details_null_clears_and_missing_key_keeps() {
        let (db, path) = temp_db("null_clears");
        let task = db
            .create_task(CreateTaskInput {
                title: "清空语义".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("create task");

        let stamp = "2026-09-11T01:00:00+00:00";
        db.update_task_details(
            &task.id,
            TaskUpdateInput {
                due_date: Some(Some(stamp.into())),
                started_at: Some(Some(stamp.into())),
                time_spent: Some(Some(30)),
                ..Default::default()
            },
        )
        .expect("fill fields");

        // 清空 due_date / started_at，同时不传 time_spent —— 后者必须原样保留
        let cleared = db
            .update_task_details(
                &task.id,
                TaskUpdateInput {
                    due_date: Some(None),
                    started_at: Some(None),
                    ..Default::default()
                },
            )
            .expect("clear fields");

        assert_eq!(cleared.due_date, None, "显式 null 应清空任务时间");
        assert_eq!(cleared.started_at, None, "显式 null 应清空开始时间");
        assert_eq!(cleared.time_spent, Some(30), "没传的字段应保留旧值");

        drop(db);
        cleanup(&path);
    }

    /// 没有起点时无从计算，应保留原值而不是清零
    #[test]
    fn completing_without_due_date_keeps_existing_time_spent() {
        let (db, path) = temp_db("status_no_due");
        let task = db
            .create_task(CreateTaskInput {
                title: "无任务时间".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("create task");

        db.update_task_details(
            &task.id,
            TaskUpdateInput {
                title: None,
                description: None,
                attachments: None,
                due_date: None,
                completed_at: None,
                started_at: None,
                time_spent: Some(Some(42)),
                ..Default::default()
            },
        )
        .expect("set time spent");

        let done = db
            .update_task_status(&task.id, TaskStatus::Completed)
            .expect("complete task");

        assert_eq!(done.time_spent, Some(42), "无起点时应保留原耗时");

        drop(db);
        cleanup(&path);
    }

    /// 列顺序契约。
    ///
    /// `map_task` 是按索引取列的，新增字段时最容易在这里静默错位
    /// （某个字段读到隔壁列的值，编译不会报错）。这里让所有字段都取非默认值，
    /// 再把三条查询路径（get / list / 回收站列表）都往返一遍。
    #[test]
    fn task_columns_stay_aligned_with_map_task() {
        let (db, path) = temp_db("columns");
        let task = db
            .create_task(CreateTaskInput {
                title: "占位".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("create task");

        db.update_task_details(
            &task.id,
            TaskUpdateInput {
                title: Some("列顺序校验".into()),
                description: Some(Some("正文".into())),
                attachments: None,
                due_date: Some(Some("2026-09-11T01:00:00+00:00".into())),
                completed_at: Some(Some("2026-09-11T02:00:00+00:00".into())),
                started_at: Some(Some("2026-09-11T01:30:00+00:00".into())),
                time_spent: Some(Some(30)),
                ..Default::default()
            },
        )
        .expect("fill all fields");

        let via_get = db.get_task(&task.id).expect("get_task");

        let page = db
            .list_tasks(TaskQuery {
                page: None,
                page_size: None,
                ..Default::default()
            })
            .expect("list_tasks");
        let via_list = page
            .items
            .iter()
            .find(|t| t.id == task.id)
            .expect("task should appear in list_tasks");

        db.delete_task(&task.id).expect("soft delete");
        let trash = db
            .list_deleted_tasks(None, 1, 10)
            .expect("list_deleted_tasks");
        let via_trash = trash
            .items
            .iter()
            .find(|t| t.id == task.id)
            .expect("task should appear in trash");

        for t in [&via_get, via_list, via_trash] {
            assert_eq!(t.title, "列顺序校验");
            assert_eq!(t.description.as_deref(), Some("正文"));
            assert_eq!(t.due_date.as_deref(), Some("2026-09-11T01:00:00+00:00"));
            assert_eq!(t.completed_at.as_deref(), Some("2026-09-11T02:00:00+00:00"));
            assert_eq!(t.started_at.as_deref(), Some("2026-09-11T01:30:00+00:00"));
            assert_eq!(t.time_spent, Some(30));
            assert!(!t.created_at.is_empty(), "created_at 不应被读到隔壁列");
            assert!(
                t.updated_at.starts_with("2026-"),
                "updated_at 不应被读到隔壁列"
            );
            assert!(t.project_id.len() > 10, "project_id 不应被读到隔壁列");
        }

        // 回收站列表刻意不取附件（base64 图片太大）
        assert!(via_trash.attachments.is_none());
        assert!(via_trash.deleted_at.is_some());

        drop(db);
        cleanup(&path);
    }

    /// 关键字搜索 + 按时间字段排序（「已完成」视图用的那套）
    #[test]
    fn keyword_filter_and_time_sorting() {
        let (db, path) = temp_db("search_sort");

        // 三条已完成任务，完成时间依次更近
        for (title, minutes_ago) in [("写周报", 90i64), ("改接口超时", 60), ("写周报终稿", 30)]
        {
            let task = db
                .create_task(CreateTaskInput {
                    title: title.into(),
                    project_id: None,
                    description: None,
                    priority: None,
                    parent_id: None,
                ..Default::default()
                })
                .expect("create task");
            // 先走状态机置为已完成，再回头把时间改成期望值
            // （update_task_status 会用「此刻」覆盖 completed_at）
            db.update_task_status(&task.id, TaskStatus::Completed)
                .expect("complete");
            let done = Utc::now() - Duration::minutes(minutes_ago);
            db.update_task_details(
                &task.id,
                TaskUpdateInput {
                    started_at: Some(Some((done - Duration::minutes(30)).to_rfc3339())),
                    completed_at: Some(Some(done.to_rfc3339())),
                    time_spent: Some(Some(30)),
                    ..Default::default()
                },
            )
            .expect("backdate");
        }

        // 再来一条未完成的，用来验证按时间排序时 NULL 沉底
        db.create_task(CreateTaskInput {
            title: "还没做".into(),
            project_id: None,
            description: None,
            priority: None,
            parent_id: None,
                ..Default::default()
        })
        .expect("create todo");

        let query = |q: TaskQuery| db.list_tasks(q).expect("list_tasks").items;

        // 关键字：只命中含「周报」的两条
        let hit = query(TaskQuery {
            keyword: Some("周报".into()),
            ..Default::default()
        });
        assert_eq!(hit.len(), 2, "关键字应只命中 2 条");

        // 空关键字 / 纯空格不应过滤掉任何东西
        let blank = query(TaskQuery {
            keyword: Some("   ".into()),
            ..Default::default()
        });
        assert_eq!(blank.len(), 4, "纯空格关键字等于不过滤");

        // 默认按完成时间降序：最近完成的在最前
        let by_completed = query(TaskQuery {
            sort_by: Some("completed_at".into()),
            ..Default::default()
        });
        assert_eq!(by_completed.len(), 4);
        assert_eq!(by_completed[0].title, "写周报终稿");
        assert_eq!(by_completed[1].title, "改接口超时");
        assert_eq!(by_completed[2].title, "写周报");
        assert_eq!(by_completed[3].title, "还没做", "没有完成时间的应沉底");

        // 升序则反过来
        let asc = query(TaskQuery {
            sort_by: Some("completed_at".into()),
            sort_desc: Some(false),
            ..Default::default()
        });
        assert_eq!(asc[0].title, "写周报");
        assert_eq!(asc[3].title, "还没做", "升序时 NULL 同样沉底");

        // 按开始时间排序也应可用
        let by_started = query(TaskQuery {
            sort_by: Some("started_at".into()),
            ..Default::default()
        });
        assert_eq!(by_started[0].title, "写周报终稿");

        // 非法排序字段必须被忽略（走白名单），既不能报错也不能注入
        let fallback = query(TaskQuery {
            sort_by: Some("title; DROP TABLE tasks".into()),
            ..Default::default()
        });
        assert_eq!(fallback.len(), 4, "非法排序字段应回落到默认排序");
        assert_eq!(
            db.list_tasks(TaskQuery::default())
                .expect("db still alive")
                .total,
            4,
            "tasks 表应完好无损"
        );

        drop(db);
        cleanup(&path);
    }

    // ---------- 密码记录 ----------

    /// 建一条密码记录的便捷函数
    fn add_password(
        db: &Database,
        name: &str,
        username: Option<&str>,
        password: &str,
        category: Option<&str>,
        note: Option<&str>,
        url: Option<&str>,
    ) -> PasswordEntry {
        db.create_password(CreatePasswordInput {
            name: name.into(),
            username: username.map(str::to_string),
            password: password.into(),
            category: category.map(str::to_string),
            note: note.map(str::to_string),
            url: url.map(str::to_string),
        })
        .expect("create password")
    }

    /// 六个字段增删改查往返都不丢
    #[test]
    fn password_entry_round_trips_through_crud() {
        let (db, path) = temp_db("password_crud");

        let created = add_password(
            &db,
            "公司邮箱",
            Some("zhangsan@example.com"),
            "P@ssw0rd",
            Some("工作"),
            Some("公司主邮箱\n备用别名"),
            Some("https://mail.example.com"),
        );
        assert_eq!(created.name, "公司邮箱");
        assert_eq!(created.username.as_deref(), Some("zhangsan@example.com"));
        assert_eq!(created.password, "P@ssw0rd");
        assert_eq!(created.category.as_deref(), Some("工作"));
        assert_eq!(created.note.as_deref(), Some("公司主邮箱\n备用别名"));
        assert_eq!(created.url.as_deref(), Some("https://mail.example.com"));

        // 读回来应完全一致
        let fetched = db.get_password(&created.id).expect("get password");
        assert_eq!(fetched.username, created.username);
        assert_eq!(fetched.password, created.password);
        assert_eq!(fetched.note, created.note);

        // 改一项，其余不动
        let updated = db
            .update_password(
                &created.id,
                UpdatePasswordInput {
                    name: Some("公司邮箱（主）".into()),
                    ..Default::default()
                },
            )
            .expect("update password");
        assert_eq!(updated.name, "公司邮箱（主）");
        assert_eq!(updated.password, "P@ssw0rd", "没传的字段应保留旧值");
        assert_eq!(updated.category.as_deref(), Some("工作"));

        // 删除后再查应 NotFound
        db.delete_password(&created.id).expect("delete password");
        match db.get_password(&created.id) {
            Err(TodoError::NotFound(_)) => {}
            other => panic!("删除后应查不到，实际 {:?}", other),
        }

        drop(db);
        cleanup(&path);
    }

    /// 关键字应命中名称/账号/分类/备注/地址，但**不能**命中密码本身
    #[test]
    fn password_search_matches_across_fields() {
        let (db, path) = temp_db("password_search");

        add_password(
            &db,
            "阿里云控制台",
            Some("aliyun_user"),
            "s3cret-pw",
            Some("云服务"),
            Some("备案主体写公司全称"),
            Some("https://aliyun.example.net"),
        );
        add_password(&db, "微信", Some("wxid_888"), "wx-secret", None, None, None);

        let hits = |kw: &str| {
            db.list_passwords(PasswordQuery {
                keyword: Some(kw.into()),
                ..Default::default()
            })
            .expect("list passwords")
            .items
        };

        assert_eq!(hits("阿里云").len(), 1, "应命中名称");
        assert_eq!(hits("aliyun_user").len(), 1, "应命中账号");
        assert_eq!(hits("云服务").len(), 1, "应命中分类");
        assert_eq!(hits("备案主体").len(), 1, "应命中备注");
        assert_eq!(hits("aliyun.example.net").len(), 1, "应命中地址");
        assert_eq!(
            hits("s3cret").len(),
            0,
            "密码内容不应参与搜索，否则会暴露到搜索框里"
        );
        assert_eq!(hits("微信").len(), 1, "应命中第二条记录");
        assert_eq!(hits("不存在的东西").len(), 0, "不相关关键字不应命中");

        // 纯空格关键字等于不过滤
        assert_eq!(
            db.list_passwords(PasswordQuery {
                keyword: Some("   ".into()),
                ..Default::default()
            })
            .expect("list passwords")
            .total,
            2
        );

        drop(db);
        cleanup(&path);
    }

    /// 分类筛选与分类聚合
    #[test]
    fn password_category_filter_and_aggregation() {
        let (db, path) = temp_db("password_category");

        add_password(&db, "A", Some("a"), "pw", Some("工作"), None, None);
        add_password(&db, "B", Some("b"), "pw", Some("工作"), None, None);
        add_password(&db, "C", Some("c"), "pw", Some("生活"), None, None);
        add_password(&db, "D", Some("d"), "pw", None, None, None);

        // 按分类精确筛选
        let work = db
            .list_passwords(PasswordQuery {
                category: Some("工作".into()),
                ..Default::default()
            })
            .expect("list passwords");
        assert_eq!(work.total, 2, "「工作」分类应有 2 条");
        assert!(work
            .items
            .iter()
            .all(|i| i.category.as_deref() == Some("工作")));

        // 空串 = 未分类
        let uncategorized = db
            .list_passwords(PasswordQuery {
                category: Some("".into()),
                ..Default::default()
            })
            .expect("list passwords");
        assert_eq!(uncategorized.total, 1, "未分类应有 1 条");
        assert_eq!(uncategorized.items[0].name, "D");

        // 分类聚合：只列已用分类，count 正确
        let categories = db.list_password_categories().expect("list categories");
        assert_eq!(categories.len(), 2, "未分类的记录不应进入分类列表");
        assert_eq!(categories[0].category, "工作");
        assert_eq!(categories[0].count, 2);
        assert_eq!(categories[1].category, "生活");
        assert_eq!(categories[1].count, 1);

        drop(db);
        cleanup(&path);
    }

    /// 名称与密码必填，超长要报错
    #[test]
    fn password_validation_rejects_blank_name_or_password() {
        let (db, path) = temp_db("password_validation");

        let blank_name = db
            .create_password(CreatePasswordInput {
                name: "   ".into(),
                username: None,
                password: "pw".into(),
                category: None,
                note: None,
                url: None,
            })
            .unwrap_err();
        assert!(
            matches!(blank_name, TodoError::ValidationError(_)),
            "空名称应报校验错误，实际 {:?}",
            blank_name
        );

        let blank_password = db
            .create_password(CreatePasswordInput {
                name: "有名字".into(),
                username: None,
                password: "".into(),
                category: None,
                note: None,
                url: None,
            })
            .unwrap_err();
        assert!(
            matches!(blank_password, TodoError::ValidationError(_)),
            "空密码应报校验错误，实际 {:?}",
            blank_password
        );

        let too_long = db
            .create_password(CreatePasswordInput {
                name: "n".repeat(PASSWORD_NAME_MAX + 1),
                username: None,
                password: "pw".into(),
                category: None,
                note: None,
                url: None,
            })
            .unwrap_err();
        assert!(
            matches!(too_long, TodoError::ValidationError(_)),
            "超长名称应报校验错误，实际 {:?}",
            too_long
        );

        // 更新时同样要校验
        let entry = add_password(&db, "正常", None, "pw", None, None, None);
        let err = db
            .update_password(
                &entry.id,
                UpdatePasswordInput {
                    password: Some(String::new()),
                    ..Default::default()
                },
            )
            .unwrap_err();
        assert!(
            matches!(err, TodoError::ValidationError(_)),
            "更新成空密码应报校验错误，实际 {:?}",
            err
        );

        drop(db);
        cleanup(&path);
    }

    /// 可空字段的三层语义：键不传 = 保留；显式 null = 清空；传值 = 写入
    #[test]
    fn password_update_preserves_or_clears_optional_fields() {
        let (db, path) = temp_db("password_update");

        let entry = add_password(
            &db,
            "原名",
            Some("user"),
            "pw",
            Some("工作"),
            Some("备注"),
            Some("https://a.example.com"),
        );

        // 只传 name：其余字段原样保留
        let renamed = db
            .update_password(
                &entry.id,
                UpdatePasswordInput {
                    name: Some("新名".into()),
                    ..Default::default()
                },
            )
            .expect("rename");
        assert_eq!(renamed.name, "新名");
        assert_eq!(renamed.username.as_deref(), Some("user"));
        assert_eq!(renamed.password, "pw");
        assert_eq!(renamed.category.as_deref(), Some("工作"));
        assert_eq!(renamed.note.as_deref(), Some("备注"));
        assert_eq!(renamed.url.as_deref(), Some("https://a.example.com"));

        // 显式 null：清空可选字段
        let cleared = db
            .update_password(
                &entry.id,
                UpdatePasswordInput {
                    username: Some(None),
                    category: Some(None),
                    note: Some(None),
                    url: Some(None),
                    ..Default::default()
                },
            )
            .expect("clear fields");
        assert_eq!(cleared.username, None, "显式 null 应清空账号");
        assert_eq!(cleared.category, None, "显式 null 应清空分类");
        assert_eq!(cleared.note, None, "显式 null 应清空备注");
        assert_eq!(cleared.url, None, "显式 null 应清空地址");
        assert_eq!(cleared.password, "pw", "没传的密码应保留旧值");

        drop(db);
        cleanup(&path);
    }

    /// 空串的可选字段应落库为 NULL；密码首尾空格要原样保留
    #[test]
    fn password_normalizes_optional_fields() {
        let (db, path) = temp_db("password_normalize");

        let entry = add_password(
            &db,
            "  带空格的名称  ",
            Some("   "),
            "  p w  ",
            Some("  "),
            Some("   "),
            Some("  "),
        );

        assert_eq!(entry.name, "带空格的名称", "名称应去掉首尾空白");
        assert_eq!(entry.username, None, "空账号应落库为 NULL");
        assert_eq!(entry.category, None, "空分类应落库为 NULL");
        assert_eq!(entry.note, None, "空备注应落库为 NULL");
        assert_eq!(entry.url, None, "空地址应落库为 NULL");
        assert_eq!(entry.password, "  p w  ", "密码首尾空格是有意义的，不能动");

        drop(db);
        cleanup(&path);
    }

    /// 迁移到 version 8 之后，password_entries 表与列都要在
    #[test]
    fn schema_migration_creates_password_entries_table() {
        let (db, path) = temp_db("password_schema");

        assert_eq!(
            db.schema_version().expect("schema version"),
            17,
            "schema 版本应升到 17（v17 Agent 看板与任务活动）"
        );

        let columns: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('password_entries')",
                [],
                |row| row.get(0),
            )
            .expect("query table info");
        assert_eq!(columns, 9, "password_entries 应有 9 列");

        let timezone_col: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('integration_sites') WHERE name = 'timezone'",
                [],
                |row| row.get(0),
            )
            .expect("site timezone column");
        assert_eq!(timezone_col, 1, "v11 应追加站点时区列");
        let resolved_col: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('operations') WHERE name = 'resolved_at'",
                [],
                |row| row.get(0),
            )
            .expect("operation resolved column");
        assert_eq!(resolved_col, 1, "v11 应追加 unknown 解除审计列");
        let supersedes_col: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('publish_outbox') WHERE name = 'supersedes_operation_id'",
                [],
                |row| row.get(0),
            )
            .expect("outbox supersedes column");
        assert_eq!(supersedes_col, 1, "v11 应追加重发操作链列");
        let recheck_col: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('remote_links') WHERE name = 'last_rechecked_at'",
                [],
                |row| row.get(0),
            )
            .expect("recheck column");
        assert_eq!(recheck_col, 1, "v12 应追加公平轮转字段");
        let origin_col: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('remote_links') WHERE name = 'origin'",
                [],
                |row| row.get(0),
            )
            .expect("origin column");
        assert_eq!(origin_col, 1, "v13 应追加来源 origin 列");
        for column in [
            "content_format",
            "raw_remote_html",
            "content_hash",
            "last_synced_desc_hash",
            "remote_desc_conflict",
        ] {
            let count: i64 = db
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('tasks') WHERE name = ?1",
                    params![column],
                    |row| row.get(0),
                )
                .expect("task content column");
            assert_eq!(count, 1, "v14 应追加 tasks.{} 列", column);
        }

        let count: u64 = db
            .conn
            .query_row("SELECT COUNT(*) FROM password_entries", [], |row| {
                row.get(0)
            })
            .expect("count rows");
        assert_eq!(count, 0, "新表初始为空");

        drop(db);
        cleanup(&path);
    }

    // ---------- 子任务 ----------

    /// 建一条顶层任务的便捷函数
    fn add_task(db: &Database, title: &str) -> Task {
        db.create_task(CreateTaskInput {
            title: title.into(),
            project_id: None,
            description: None,
            priority: None,
            parent_id: None,
                ..Default::default()
        })
        .expect("create task")
    }

    /// 建一条子任务的便捷函数
    fn add_subtask(db: &Database, parent: &Task, title: &str) -> Task {
        db.create_task(CreateTaskInput {
            title: title.into(),
            project_id: None,
            description: None,
            priority: None,
            parent_id: Some(parent.id.clone()),
                ..Default::default()
        })
        .expect("create subtask")
    }

    /// 子任务继承父任务的项目，并记录自己的开始 / 完成时间
    #[test]
    fn subtask_inherits_project_and_records_its_own_timeline() {
        let (db, path) = temp_db("subtask_timeline");

        let parent = add_task(&db, "主任务");
        let sub = add_subtask(&db, &parent, "子任务");

        assert_eq!(sub.parent_id.as_deref(), Some(parent.id.as_str()));
        assert_eq!(
            sub.project_id, parent.project_id,
            "子任务应继承父任务的项目"
        );

        // 子任务走的是和主任务同一套状态机：进行中打点，完成时记录完成时间与耗时
        let started = db
            .update_task_status(&sub.id, TaskStatus::InProgress)
            .expect("start subtask");
        assert!(
            started.started_at.is_some(),
            "子任务进入进行中应记录开始时间"
        );

        let done = db
            .update_task_status(&sub.id, TaskStatus::Completed)
            .expect("complete subtask");
        assert!(done.completed_at.is_some(), "子任务完成应记录完成时间");
        assert!(done.time_spent.is_some(), "子任务完成应算出耗时");

        // 父任务的状态与子任务**不联动**：子任务完成了，父任务仍是待办
        let parent_now = db.get_task(&parent.id).expect("get parent");
        assert_eq!(
            parent_now.status,
            TaskStatus::Todo,
            "子任务全部完成也不该自动改父任务状态"
        );
        assert!(
            parent_now.completed_at.is_none(),
            "父任务不应被自动标记完成"
        );

        drop(db);
        cleanup(&path);
    }

    /// 子任务不出现在任务列表、计数、日历与统计里
    #[test]
    fn subtasks_are_excluded_from_global_aggregates() {
        let (db, path) = temp_db("subtask_aggregates");

        let parent = add_task(&db, "主任务");
        add_subtask(&db, &parent, "子任务一");
        add_subtask(&db, &parent, "子任务二");

        // 任务列表只返回顶层任务
        let page = db.list_tasks(TaskQuery::default()).expect("list tasks");
        assert_eq!(page.total, 1, "列表不应包含子任务");
        assert_eq!(page.items[0].id, parent.id);

        // 侧栏计数只算顶层任务
        let counts = db.get_task_counts().expect("counts");
        assert_eq!(counts.inbox, 1, "计数不应把子任务算进去");

        // 统计页存量只算顶层任务
        let stats = db.get_task_stats().expect("stats");
        assert_eq!(stats.todo, 1, "统计不应把子任务算进去");

        // 日历只统计顶层任务
        let today = Utc::now().format("%Y-%m-%d").to_string();
        let activity = db
            .get_daily_activity(&today, &today)
            .expect("daily activity");
        let created: u64 = activity.iter().map(|a| a.created_count).sum();
        assert_eq!(created, 1, "日历不应把子任务算进去");

        drop(db);
        cleanup(&path);
    }

    /// 删除主任务会连带软删除子任务，恢复时一起回来
    #[test]
    fn deleting_parent_cascades_to_subtasks_and_restore_brings_them_back() {
        let (db, path) = temp_db("subtask_cascade");

        let parent = add_task(&db, "主任务");
        let sub = add_subtask(&db, &parent, "子任务");

        db.delete_task(&parent.id).expect("delete parent");

        // 回收站只展示顶层任务
        let trash = db.list_deleted_tasks(None, 1, 0).expect("list deleted");
        assert_eq!(trash.total, 1, "回收站只应有主任务");
        assert_eq!(trash.items[0].id, parent.id);

        // 子任务被连带软删除，对外不可见
        let visible = db.list_subtasks(None).expect("list subtasks");
        assert!(visible.is_empty(), "主任务删除后子任务不应再出现");
        let sub_after = db.get_task(&sub.id).expect("get subtask");
        assert!(sub_after.deleted_at.is_some(), "子任务应被连带软删除");

        // 恢复主任务时子任务一起回来
        db.restore_task(&parent.id).expect("restore parent");
        let visible = db.list_subtasks(None).expect("list subtasks");
        assert_eq!(visible.len(), 1, "恢复后子任务应重新出现");
        assert_eq!(visible[0].id, sub.id);
        let sub_after = db.get_task(&sub.id).expect("get subtask");
        assert!(sub_after.deleted_at.is_none(), "子任务应被连带恢复");

        drop(db);
        cleanup(&path);
    }

    /// 删除子任务是**永久删除**（回收站只管顶层任务，软删除的子任务没人能恢复）
    #[test]
    fn deleting_subtask_is_permanent() {
        let (db, path) = temp_db("subtask_delete");

        let parent = add_task(&db, "主任务");
        let sub = add_subtask(&db, &parent, "子任务");

        db.delete_task(&sub.id).expect("delete subtask");

        match db.get_task(&sub.id) {
            Err(TodoError::NotFound(_)) => {}
            other => panic!("子任务应被彻底删除，实际 {:?}", other),
        }

        // 父任务不受影响
        let parent_now = db.get_task(&parent.id).expect("get parent");
        assert!(parent_now.deleted_at.is_none(), "删除子任务不该动主任务");

        drop(db);
        cleanup(&path);
    }

    /// 彻底删除主任务时，子任务由外键级联删除，不会变成孤儿
    #[test]
    fn purging_parent_removes_its_subtasks() {
        let (db, path) = temp_db("subtask_purge");

        let parent = add_task(&db, "主任务");
        let sub = add_subtask(&db, &parent, "子任务");

        db.delete_task(&parent.id).expect("delete parent");
        db.purge_task(&parent.id).expect("purge parent");

        match db.get_task(&sub.id) {
            Err(TodoError::NotFound(_)) => {}
            other => panic!("主任务彻底删除后子任务应一并消失，实际 {:?}", other),
        }

        drop(db);
        cleanup(&path);
    }

    /// 子任务不能有子任务（只允许一层嵌套）
    #[test]
    fn subtasks_cannot_nest_further() {
        let (db, path) = temp_db("subtask_nesting");

        let parent = add_task(&db, "主任务");
        let sub = add_subtask(&db, &parent, "子任务");

        let err = db
            .create_task(CreateTaskInput {
                title: "孙任务".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: Some(sub.id.clone()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(
            matches!(err, TodoError::ValidationError(_)),
            "子任务不应再有子任务，实际 {:?}",
            err
        );

        drop(db);
        cleanup(&path);
    }

    /// 主任务换项目时，子任务跟着一起走
    #[test]
    fn moving_parent_moves_its_subtasks() {
        let (db, path) = temp_db("subtask_move");

        let parent = add_task(&db, "主任务");
        let sub = add_subtask(&db, &parent, "子任务");

        let other = db
            .create_project(CreateProjectInput {
                name: "另一个项目".into(),
                color: None,
                icon: None,
            })
            .expect("create project");

        db.move_task(&parent.id, &other.id).expect("move parent");

        let sub_after = db.get_task(&sub.id).expect("get subtask");
        assert_eq!(sub_after.project_id, other.id, "子任务应跟着主任务换项目");

        drop(db);
        cleanup(&path);
    }

    // ---------- 来源标识（item110） ----------

    use crate::models::integration::{IntegrationSiteInput, RemoteTaskData};
    use crate::storage::integration::ImportOutcome;
    use serde_json::json;

    fn origin_site(db: &Database) -> crate::models::integration::SiteConfig {
        db.create_site(&IntegrationSiteInput {
            name: "测试站点".into(),
            base_url: "http://z.local".into(),
            profile_ref: Some("default".into()),
            account: Some("alice".into()),
            display_name: None,
            timezone: None,
            execution_ids: vec![1],
            history_days: Some(90),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .expect("create site")
    }

    fn origin_remote(id: &str, status: &str) -> RemoteTaskData {
        RemoteTaskData {
            id: id.into(),
            title: format!("远端 {}", id),
            description: None,
            status: status.into(),
            closed_reason: None,
            assigned_to: Some("alice".into()),
            opened_by: Some("alice".into()),
            finished_by: None,
            closed_by: None,
            canceled_by: None,
            execution_id: Some(1),
            project_id: Some(1),
            story_id: None,
            module_id: None,
            task_type: None,
            priority: Some(2),
            estimate: None,
            consumed: None,
            left: None,
            est_started: None,
            deadline: None,
            real_started: None,
            finished_date: None,
            closed_date: None,
            canceled_date: None,
            last_edited_date: None,
            opened_date: None,
            web_url: Some(format!("http://z.local/task-{}.html", id)),
            raw: json!({"id": id, "status": status}),
        }
    }

    /// 同步导入的来源 DTO：provider/origin/编号/链接齐全；本地任务不误标；
    /// 历史链接（origin 为 NULL）显示 unknown，但 provider 仍可证实。
    #[test]
    fn remote_source_fields_cover_import_local_and_history() {
        let (db, path) = temp_db("origin_fields");
        let site = origin_site(&db);
        assert_eq!(site.provider, "zentao", "站点 provider 是来源的证据");

        // 本地任务：没有 remote_links 就没有来源，标题带“禅道”也不行。
        let local = add_task(&db, "本地任务（标题含禅道）");
        let loaded = db.get_task(&local.id).expect("get local");
        assert!(loaded.remote.is_none(), "本地任务不得误标来源");

        // 同步导入：origin = imported，provider 取站点配置。
        let mut warnings = Vec::new();
        let outcome = db
            .apply_remote_task(&site, &origin_remote("91", "doing"), &mut warnings)
            .expect("apply remote");
        let imported_id = match outcome {
            ImportOutcome::Created(id) => id,
            other => panic!("新远端对象应创建本地任务，实际 {:?}", other),
        };
        let imported = db.get_task(&imported_id).expect("get imported");
        let remote = imported.remote.as_ref().expect("导入任务应有来源");
        assert_eq!(remote.provider, "zentao");
        assert_eq!(remote.origin, "imported");
        assert_eq!(remote.remote_id, "91");
        assert_eq!(remote.site_name, "测试站点");
        assert!(remote.web_url.is_some());

        // 历史（v13 之前）链接 origin 为 NULL：显示 unknown，不编造导入事实；
        // provider 与编号/链接照常返回，徽标不消失。
        db.conn
            .execute("UPDATE remote_links SET origin = NULL", params![])
            .expect("clear origin");
        let historical = db.get_task(&imported_id).expect("get historical");
        let remote = historical.remote.as_ref().expect("历史关联仍应有来源");
        assert_eq!(remote.origin, "unknown");
        assert_eq!(remote.provider, "zentao");
        assert_eq!(remote.remote_id, "91");

        // 来源与可用性分开：inaccessible 只改 availability，不改 origin/provider。
        db.conn
            .execute(
                "UPDATE remote_links SET origin = 'imported', availability = 'inaccessible'",
                params![],
            )
            .expect("mark inaccessible");
        let offline = db.get_task(&imported_id).expect("get offline");
        let remote = offline.remote.as_ref().expect("离线时来源仍应返回");
        assert_eq!(remote.origin, "imported");
        assert_eq!(remote.availability, "inaccessible");

        drop(db);
        cleanup(&path);
    }

    /// schema v13：可证实的发布历史回填 published；不可证实的保持 unknown。
    #[test]
    fn migration_backfills_only_provable_publish_origins() {
        let (db, path) = temp_db("origin_backfill");
        let site = origin_site(&db);

        // 一条由 succeeded 发布 outbox 证明的链接 → 回填 published。
        let mut warnings = Vec::new();
        let imported = match db
            .apply_remote_task(&site, &origin_remote("7", "wait"), &mut warnings)
            .expect("apply remote")
        {
            ImportOutcome::Created(id) => id,
            other => panic!("应创建本地任务，实际 {:?}", other),
        };
        db.conn
            .execute("UPDATE remote_links SET origin = NULL", params![])
            .expect("clear origin");
        db.conn
            .execute(
                "INSERT INTO publish_outbox
                 (operation_id, space_id, task_id, site_id, scope_id, idempotency_key, payload_hash, payload_json, expected_revision, state, attempts, remote_id, remote_web_url, last_error, created_at, updated_at)
                 VALUES ('op-1', 'space', ?1, ?2, NULL, 'k1', 'h1', '{}', 1, 'succeeded', 1, '7', NULL, NULL, '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00')",
                params![imported, site.id],
            )
            .expect("insert outbox");

        // 一条无任何证明的链接 → 保持 NULL（unknown）。
        let unproven = match db
            .apply_remote_task(&site, &origin_remote("8", "wait"), &mut warnings)
            .expect("apply remote 2")
        {
            ImportOutcome::Created(id) => id,
            other => panic!("应创建本地任务，实际 {:?}", other),
        };
        db.conn
            .execute("UPDATE remote_links SET origin = NULL", params![])
            .expect("clear origin again");

        // 手动执行与 v13 相同的回填语句（新库已到 v13，这里只验证语义）。
        db.conn
            .execute(
                "UPDATE remote_links SET origin = 'published'
                 WHERE origin IS NULL AND local_task_id IS NOT NULL
                   AND EXISTS (
                     SELECT 1 FROM publish_outbox po
                     WHERE po.state = 'succeeded'
                       AND po.site_id = remote_links.site_id
                       AND po.remote_id = remote_links.remote_id
                       AND po.task_id = remote_links.local_task_id
                   )",
                params![],
            )
            .expect("backfill");

        let proven = db.get_task(&imported).expect("get proven").remote.unwrap();
        assert_eq!(
            proven.origin, "published",
            "succeeded outbox 可证明发布来源"
        );
        let unknown = db.get_task(&unproven).expect("get unknown").remote.unwrap();
        assert_eq!(unknown.origin, "unknown", "无证明的关联不得猜成导入或发布");

        drop(db);
        cleanup(&path);
    }

    // ---------- v14 统一内容模型 ----------

    fn remote_with_desc(id: &str, status: &str, desc: &str) -> RemoteTaskData {
        let mut remote = origin_remote(id, status);
        remote.description = Some(desc.to_string());
        remote.raw = json!({"id": id, "status": status, "desc": desc});
        remote
    }

    /// 把临时库降级成 v12/v13 形态：删掉 v14 追加列（v12 时连 v13 的 origin 也删），
    /// 再移除对应迁移记录，让下一次 Database::new 真正重跑迁移。
    fn downgrade_below_v14(path: &std::path::Path, also_v13: bool) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "ALTER TABLE tasks DROP COLUMN content_format;
             ALTER TABLE tasks DROP COLUMN raw_remote_html;
             ALTER TABLE tasks DROP COLUMN content_hash;
             ALTER TABLE tasks DROP COLUMN last_synced_desc_hash;
             ALTER TABLE tasks DROP COLUMN remote_desc_conflict;
             ALTER TABLE remote_file_cache DROP COLUMN principal_key;
             ALTER TABLE remote_file_cache DROP COLUMN principal_account;
             DROP INDEX IF EXISTS idx_tasks_assignee;
             DROP INDEX IF EXISTS idx_tasks_stage;
             ALTER TABLE tasks DROP COLUMN assignee;
             ALTER TABLE tasks DROP COLUMN source;
             ALTER TABLE tasks DROP COLUMN progress;
             ALTER TABLE tasks DROP COLUMN stage;
             ALTER TABLE tasks DROP COLUMN external_ref;
             DELETE FROM schema_migrations WHERE version >= 14;",
        )
        .unwrap();
        if also_v13 {
            conn.execute_batch(
                "ALTER TABLE remote_links DROP COLUMN origin;
                 DELETE FROM schema_migrations WHERE version >= 13;",
            )
            .unwrap();
        }
        let _: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
    }

    fn seed_legacy_content_rows(db: &Database) -> (String, String, String) {
        let site = origin_site(db);
        let mut warnings = Vec::new();
        // 远端正文与本地一致：升级后应回填 html。
        let equal_id = match db
            .apply_remote_task(
                &site,
                &remote_with_desc("501", "wait", "<p>相同正文</p>"),
                &mut warnings,
            )
            .expect("apply equal")
        {
            ImportOutcome::Created(id) => id,
            other => panic!("应创建，实际 {:?}", other),
        };
        // 远端有正文，但本地已被改写：升级后应回填 unknown，不能当 HTML。
        let edited_id = match db
            .apply_remote_task(
                &site,
                &remote_with_desc("502", "wait", "<p>远端旧正文</p>"),
                &mut warnings,
            )
            .expect("apply edited")
        {
            ImportOutcome::Created(id) => id,
            other => panic!("应创建，实际 {:?}", other),
        };
        db.update_task_details(
            &edited_id,
            TaskUpdateInput {
                description: Some(Some("本地已改写".into())),
                content_format: Some("markdown".into()),
                ..Default::default()
            },
        )
        .expect("local edit");
        // 纯本地任务：应回填 markdown。
        let local = db
            .create_task(CreateTaskInput {
                title: "纯本地".into(),
                project_id: None,
                description: Some("本地正文".into()),
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("local task");
        (equal_id, edited_id, local.id)
    }

    fn assert_legacy_content_backfill(db: &Database, equal: &str, edited: &str, local: &str) {
        let equal_task = db.get_task(equal).expect("equal task");
        assert_eq!(
            equal_task.content_format.as_deref(),
            Some("html"),
            "与快照 desc 完全一致的历史任务应回填 html"
        );
        assert_eq!(
            equal_task.last_synced_desc_hash,
            Some(crate::services::content::compute_content_hash(
                "html",
                Some("<p>相同正文</p>")
            )),
            "应记录可证实的远端正文指纹"
        );
        assert_eq!(equal_task.description.as_deref(), Some("<p>相同正文</p>"));

        let edited_task = db.get_task(edited).expect("edited task");
        assert_eq!(
            edited_task.content_format.as_deref(),
            Some("unknown"),
            "正文与快照不一致时不得一刀切成 html"
        );
        assert_eq!(
            edited_task.description.as_deref(),
            Some("本地已改写"),
            "迁移不得改写本地正文"
        );

        let local_task = db.get_task(local).expect("local task");
        assert_eq!(local_task.content_format.as_deref(), Some("markdown"));
        assert!(local_task.content_hash.is_some(), "存量正文应补算指纹");
    }

    #[test]
    fn migrates_v13_to_v14_and_backfills_content_safely() {
        let (db, path) = temp_db("v14_from_v13");
        let (equal, edited, local) = seed_legacy_content_rows(&db);
        drop(db);
        downgrade_below_v14(&path, false);

        // 真实重跑 v14 迁移 + Rust 回填。
        let db = Database::new(&path).expect("reopen v13 -> v14");
        assert_eq!(db.schema_version().unwrap(), 17);
        assert_legacy_content_backfill(&db, &equal, &edited, &local);

        drop(db);
        cleanup(&path);
    }

    #[test]
    fn migrates_v12_to_v14_in_one_open() {
        let (db, path) = temp_db("v14_from_v12");
        let (equal, edited, local) = seed_legacy_content_rows(&db);
        drop(db);
        downgrade_below_v14(&path, true);

        let db = Database::new(&path).expect("reopen v12 -> v14");
        assert_eq!(
            db.schema_version().unwrap(),
            17,
            "v13/v14/v15/v16/v17 应一次补齐"
        );
        assert_legacy_content_backfill(&db, &equal, &edited, &local);

        drop(db);
        cleanup(&path);
    }

    #[test]
    fn migrates_v15_to_v16_adds_principal_binding_without_losing_cache_rows() {
        let (db, path) = temp_db("v16_from_v15");
        let site = origin_site(&db);
        db.upsert_remote_file_cache(&crate::models::integration::RemoteFileCacheRecord {
            site_id: site.id.clone(),
            file_id: "91".into(),
            local_task_id: Some("task-1".into()),
            object_type: Some("task".into()),
            object_id: Some("700".into()),
            mime: "image/png".into(),
            size_bytes: 12,
            sha256: "abc".into(),
            cache_key: "91-0123456789abcdef.png".into(),
            source: "zentao".into(),
            read_state: "cached".into(),
            site_origin: "http://z.local:80".into(),
            principal_key: None,
            principal_account: None,
            fetched_at: "2026-01-01T00:00:00+00:00".into(),
            expires_at: None,
            last_verified_at: None,
        })
        .unwrap();
        drop(db);

        // 模拟 v15：删掉 v16/v17 列与迁移记录，但保留缓存行。
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "ALTER TABLE remote_file_cache DROP COLUMN principal_key;
             ALTER TABLE remote_file_cache DROP COLUMN principal_account;
             DROP INDEX IF EXISTS idx_tasks_assignee;
             DROP INDEX IF EXISTS idx_tasks_stage;
             ALTER TABLE tasks DROP COLUMN assignee;
             ALTER TABLE tasks DROP COLUMN source;
             ALTER TABLE tasks DROP COLUMN progress;
             ALTER TABLE tasks DROP COLUMN stage;
             ALTER TABLE tasks DROP COLUMN external_ref;
             DELETE FROM schema_migrations WHERE version >= 16;",
        )
        .unwrap();
        let _: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
        drop(conn);

        let db = Database::new(&path).expect("reopen v15 -> v16");
        assert_eq!(db.schema_version().unwrap(), 17);
        let record = db
            .get_remote_file_cache(&site.id, "91")
            .unwrap()
            .expect("v15 缓存行应保留");
        assert_eq!(record.sha256, "abc");
        assert!(
            record.principal_key.is_none(),
            "旧 v15 记录主体为空，读取时按 stale 回到源校验"
        );
        drop(db);
        cleanup(&path);
    }

    #[test]
    fn sync_never_overwrites_locally_edited_description_and_marks_conflict() {
        let (db, path) = temp_db("content_conflict");
        let site = origin_site(&db);
        let mut warnings = Vec::new();
        let id = match db
            .apply_remote_task(
                &site,
                &remote_with_desc("601", "wait", "<p>v1</p>"),
                &mut warnings,
            )
            .expect("apply v1")
        {
            ImportOutcome::Created(id) => id,
            other => panic!("应创建，实际 {:?}", other),
        };

        // 本地编辑为 Markdown。
        db.update_task_details(
            &id,
            TaskUpdateInput {
                description: Some(Some("本地 markdown".into())),
                content_format: Some("markdown".into()),
                ..Default::default()
            },
        )
        .expect("local edit");

        // 远端正文变化：不得覆盖本地，只更新 raw 并标记冲突。
        db.apply_remote_task(
            &site,
            &remote_with_desc("601", "doing", "<p>v2</p>"),
            &mut warnings,
        )
        .expect("apply v2");
        let after = db.get_task(&id).expect("after v2");
        assert_eq!(after.description.as_deref(), Some("本地 markdown"));
        assert_eq!(after.content_format.as_deref(), Some("markdown"));
        assert!(after.remote_desc_conflict, "远端变化应标记冲突");
        let src = db.load_content_source(&id).expect("source");
        assert_eq!(src.raw_remote_html.as_deref(), Some("<p>v2</p>"));
        assert!(
            crate::services::content::derive_view(&src, false).local_edited,
            "本地正文已偏离上次同步指纹"
        );

        // 远端未再变化：冲突标记保持，不反复改写。
        db.apply_remote_task(
            &site,
            &remote_with_desc("601", "doing", "<p>v2</p>"),
            &mut warnings,
        )
        .expect("apply v2 again");
        let still = db.get_task(&id).expect("still");
        assert_eq!(still.description.as_deref(), Some("本地 markdown"));
        assert!(still.remote_desc_conflict);

        // 显式采用远端：覆盖本地并清除冲突。
        let adopted = db
            .adopt_remote_description(&id, Some(after.revision))
            .expect("adopt remote");
        assert_eq!(adopted.description.as_deref(), Some("<p>v2</p>"));
        assert_eq!(adopted.content_format.as_deref(), Some("html"));
        assert!(!adopted.remote_desc_conflict);
        assert_eq!(adopted.content_hash, adopted.last_synced_desc_hash);

        // 采用后本地未编辑，远端再变化应自动采用。
        db.apply_remote_task(
            &site,
            &remote_with_desc("601", "doing", "<p>v3</p>"),
            &mut warnings,
        )
        .expect("apply v3");
        let v3 = db.get_task(&id).expect("v3");
        assert_eq!(v3.description.as_deref(), Some("<p>v3</p>"));
        assert!(!v3.remote_desc_conflict);

        drop(db);
        cleanup(&path);
    }

    #[test]
    fn local_writes_declare_format_and_refresh_hash() {
        let (db, path) = temp_db("content_local_write");
        let task = db
            .create_task(CreateTaskInput {
                title: "本地".into(),
                project_id: None,
                description: Some("# 标题".into()),
                priority: None,
                parent_id: None,
                ..Default::default()
            })
            .expect("create");
        assert_eq!(task.content_format.as_deref(), Some("markdown"));
        let hash = task.content_hash.clone().expect("content hash");

        let updated = db
            .update_task_details(
                &task.id,
                TaskUpdateInput {
                    description: Some(Some("纯文本".into())),
                    content_format: Some("plain".into()),
                    ..Default::default()
                },
            )
            .expect("update");
        assert_eq!(updated.content_format.as_deref(), Some("plain"));
        assert_ne!(updated.content_hash, Some(hash), "正文变化必须刷新指纹");
        assert_eq!(
            updated.content_hash,
            Some(crate::services::content::compute_content_hash(
                "plain",
                Some("纯文本")
            ))
        );

        // 只改标题不应改动正文格式/指纹。
        let title_only = db
            .update_task_details(
                &task.id,
                TaskUpdateInput {
                    title: Some("新标题".into()),
                    ..Default::default()
                },
            )
            .expect("title only");
        assert_eq!(title_only.content_format.as_deref(), Some("plain"));
        assert_eq!(title_only.content_hash, updated.content_hash);

        // 本地写入拒绝 html。
        let rejected = db.update_task_details(
            &task.id,
            TaskUpdateInput {
                description: Some(Some("<p>x</p>".into())),
                content_format: Some("html".into()),
                ..Default::default()
            },
        );
        assert!(rejected.is_err(), "本地更新不得写入 html");

        drop(db);
        cleanup(&path);
    }
}
