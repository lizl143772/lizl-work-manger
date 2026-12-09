use std::str::FromStr;

use tauri::State;

use crate::commands::CommandResult;
use crate::AppState;
use todo_core::{
    AgentInfo, CreateTaskInput, DailyActivity, Task, TaskActivity, TaskQuery, TaskStatus,
};

#[tauri::command]
pub fn list_tasks(state: State<AppState>, query: TaskQuery) -> CommandResult<todo_core::TaskPage> {
    Ok(state.service.list_tasks(query)?)
}

/// 列出子任务；`parent_id` 传空表示返回全部子任务（前端在本地按主任务分组）
#[tauri::command]
pub fn list_subtasks(
    state: State<AppState>,
    parent_id: Option<String>,
) -> CommandResult<Vec<Task>> {
    Ok(state
        .service
        .with_db(|db| db.list_subtasks(parent_id.as_deref()))?)
}

#[tauri::command]
pub fn get_task(state: State<AppState>, task_id: String) -> CommandResult<Task> {
    Ok(state.service.get_task_full(&task_id)?)
}

/// 统一内容视图（干净 Markdown + 结构化附件元数据）；与 MCP `wm_get_task` 同源。
#[tauri::command]
pub fn get_task_content(
    state: State<AppState>,
    task_id: String,
    include_raw: Option<bool>,
) -> CommandResult<todo_core::ContentView> {
    Ok(state
        .service
        .get_task_content(&task_id, include_raw.unwrap_or(false))?)
}

/// 采用远端保真正文（清除冲突标记）；只有用户显式触发。
#[tauri::command]
pub fn adopt_remote_content(
    state: State<AppState>,
    task_id: String,
    expected_revision: Option<i64>,
) -> CommandResult<Task> {
    Ok(state
        .service
        .adopt_remote_content(&task_id, expected_revision)?)
}

/// 按需读取禅道站内图片（受控下载/缓存）；返回 base64 供页面转 Blob URL 展示。
#[tauri::command]
pub fn get_task_attachment(
    state: State<AppState>,
    task_id: String,
    attachment_id: String,
    max_bytes: Option<u64>,
) -> CommandResult<todo_core::FetchedAttachmentView> {
    Ok(state
        .service
        .fetch_task_attachment(&task_id, &attachment_id, max_bytes)?
        .to_view())
}

#[tauri::command]
pub fn create_task(state: State<AppState>, input: CreateTaskInput) -> CommandResult<Task> {
    Ok(state.service.create_task(input, None)?)
}

#[tauri::command]
pub fn update_task_status(
    state: State<AppState>,
    task_id: String,
    status: String,
) -> CommandResult<Task> {
    let st = TaskStatus::from_str(&status)?;
    Ok(state.service.update_task_status(&task_id, st)?)
}

#[tauri::command]
pub fn update_task_priority(
    state: State<AppState>,
    task_id: String,
    priority: u8,
) -> CommandResult<Task> {
    Ok(state.service.update_task_priority(&task_id, priority)?)
}

#[tauri::command]
pub fn update_task_details(
    state: State<'_, AppState>,
    id: String,
    input: todo_core::models::task::TaskUpdateInput,
) -> CommandResult<Task> {
    Ok(state.service.update_task(&id, input)?)
}

#[tauri::command]
pub fn move_task(
    state: State<AppState>,
    task_id: String,
    project_id: String,
) -> CommandResult<Task> {
    Ok(state.service.move_task(&task_id, &project_id)?)
}

#[tauri::command]
pub fn delete_task(state: State<AppState>, task_id: String) -> CommandResult<Task> {
    Ok(state.service.delete_task(&task_id)?)
}

#[tauri::command]
pub fn restore_task(state: State<AppState>, task_id: String) -> CommandResult<Task> {
    Ok(state.service.restore_task(&task_id)?)
}

/// 日历视图：取 [from, to]（本地日期 YYYY-MM-DD，闭区间）内每天的活跃度汇总
#[tauri::command]
pub fn get_daily_activity(
    state: State<AppState>,
    from: String,
    to: String,
) -> CommandResult<Vec<DailyActivity>> {
    Ok(state.service.get_daily_activity(&from, &to)?)
}

// ---------- 回收站 ----------

#[tauri::command]
pub fn list_deleted_tasks(
    state: State<AppState>,
    keyword: Option<String>,
    page: Option<u32>,
    page_size: Option<u32>,
) -> CommandResult<todo_core::TaskPage> {
    Ok(state
        .service
        .list_deleted_tasks(keyword, page.unwrap_or(1), page_size.unwrap_or(200))?)
}

#[tauri::command]
pub fn purge_task(state: State<AppState>, task_id: String) -> CommandResult<()> {
    Ok(state.service.purge_task(&task_id)?)
}

#[tauri::command]
pub fn purge_deleted_tasks(state: State<AppState>) -> CommandResult<u64> {
    Ok(state.service.purge_deleted_tasks()?)
}

#[tauri::command]
pub fn purge_expired_deleted_tasks(
    state: State<AppState>,
    retention_days: i64,
) -> CommandResult<u64> {
    Ok(state.service.purge_expired_deleted_tasks(retention_days)?)
}

// ---------- 统计 ----------

#[tauri::command]
pub fn get_task_stats(state: State<AppState>) -> CommandResult<todo_core::TaskStats> {
    Ok(state.service.get_task_stats()?)
}

// ---------- Agent 看板与我的待办 ----------

#[tauri::command]
pub fn list_agents(state: State<AppState>) -> CommandResult<Vec<AgentInfo>> {
    Ok(state.service.list_agents()?)
}

#[tauri::command]
pub fn list_task_activities(
    state: State<AppState>,
    task_id: String,
    limit: Option<u32>,
) -> CommandResult<Vec<TaskActivity>> {
    Ok(state.service.list_task_activities(&task_id, limit)?)
}

#[tauri::command]
pub fn list_agent_activities(
    state: State<AppState>,
    agent: String,
    limit: Option<u32>,
) -> CommandResult<Vec<TaskActivity>> {
    Ok(state.service.list_agent_activities(&agent, limit)?)
}

#[tauri::command]
pub fn list_my_todo_tasks(state: State<AppState>) -> CommandResult<Vec<Task>> {
    Ok(state.service.list_my_todo_tasks()?)
}
