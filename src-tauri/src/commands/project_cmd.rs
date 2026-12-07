use tauri::State;

use crate::commands::CommandResult;
use crate::AppState;
use todo_core::{CreateProjectInput, Project, TaskCountsSummary, UpdateProjectInput};

#[tauri::command]
pub fn list_projects(
    state: State<AppState>,
    include_archived: bool,
) -> CommandResult<Vec<Project>> {
    Ok(state.service.list_projects(include_archived)?)
}

#[tauri::command]
pub fn create_project(state: State<AppState>, input: CreateProjectInput) -> CommandResult<Project> {
    Ok(state.service.with_db(|db| db.create_project(input))?)
}

#[tauri::command]
pub fn update_project(
    state: State<AppState>,
    project_id: String,
    input: UpdateProjectInput,
) -> CommandResult<Project> {
    Ok(state
        .service
        .with_db(|db| db.update_project(&project_id, input))?)
}

#[tauri::command]
pub fn archive_project(state: State<AppState>, project_id: String) -> CommandResult<Project> {
    Ok(state
        .service
        .with_db(|db| db.archive_project(&project_id))?)
}

#[tauri::command]
pub fn delete_project(state: State<AppState>, project_id: String) -> CommandResult<()> {
    Ok(state.service.with_db(|db| db.delete_project(&project_id))?)
}

#[tauri::command]
pub fn get_task_counts(state: State<AppState>) -> CommandResult<TaskCountsSummary> {
    Ok(state.service.get_task_counts()?)
}
