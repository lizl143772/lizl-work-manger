use tauri::State;

use crate::commands::CommandResult;
use crate::AppState;
use todo_core::{
    CreatePasswordInput, PasswordCategory, PasswordEntry, PasswordPage, PasswordQuery,
    UpdatePasswordInput,
};

#[tauri::command]
pub fn list_passwords(state: State<AppState>, query: PasswordQuery) -> CommandResult<PasswordPage> {
    Ok(state.service.with_db(|db| db.list_passwords(query))?)
}

#[tauri::command]
pub fn create_password(
    state: State<AppState>,
    input: CreatePasswordInput,
) -> CommandResult<PasswordEntry> {
    Ok(state.service.with_db(|db| db.create_password(input))?)
}

#[tauri::command]
pub fn update_password(
    state: State<AppState>,
    password_id: String,
    input: UpdatePasswordInput,
) -> CommandResult<PasswordEntry> {
    Ok(state
        .service
        .with_db(|db| db.update_password(&password_id, input))?)
}

#[tauri::command]
pub fn delete_password(state: State<AppState>, password_id: String) -> CommandResult<()> {
    Ok(state
        .service
        .with_db(|db| db.delete_password(&password_id))?)
}

#[tauri::command]
pub fn list_password_categories(state: State<AppState>) -> CommandResult<Vec<PasswordCategory>> {
    Ok(state.service.with_db(|db| db.list_password_categories())?)
}
