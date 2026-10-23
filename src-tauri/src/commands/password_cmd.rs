use tauri::State;
use crate::AppState;
use crate::commands::CommandResult;
use todo_core::{
    PasswordEntry, CreatePasswordInput, UpdatePasswordInput, PasswordQuery, PasswordPage,
    PasswordCategory,
};

#[tauri::command]
pub fn list_passwords(state: State<AppState>, query: PasswordQuery) -> CommandResult<PasswordPage> {
    let db = state.db.lock().unwrap();
    let res = db.list_passwords(query)?;
    Ok(res)
}

#[tauri::command]
pub fn create_password(state: State<AppState>, input: CreatePasswordInput) -> CommandResult<PasswordEntry> {
    let db = state.db.lock().unwrap();
    let res = db.create_password(input)?;
    Ok(res)
}

#[tauri::command]
pub fn update_password(
    state: State<AppState>,
    password_id: String,
    input: UpdatePasswordInput,
) -> CommandResult<PasswordEntry> {
    let db = state.db.lock().unwrap();
    let res = db.update_password(&password_id, input)?;
    Ok(res)
}

#[tauri::command]
pub fn delete_password(state: State<AppState>, password_id: String) -> CommandResult<()> {
    let db = state.db.lock().unwrap();
    db.delete_password(&password_id)?;
    Ok(())
}

#[tauri::command]
pub fn list_password_categories(state: State<AppState>) -> CommandResult<Vec<PasswordCategory>> {
    let db = state.db.lock().unwrap();
    let res = db.list_password_categories()?;
    Ok(res)
}
