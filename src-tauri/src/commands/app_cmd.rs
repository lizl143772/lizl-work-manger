use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, State};
use todo_core::Database;
use crate::{config, default_db_path, AppState};
use crate::commands::{CommandError, CommandResult};

#[derive(Serialize)]
pub struct AppInfo {
    /// 当前使用的 SQLite 文件绝对路径（设置页展示用）
    pub db_path: String,
    /// 默认位置（不选自定义路径时的回落位置）
    pub default_db_path: String,
    pub version: String,
    /// 数据库 schema 版本
    pub schema_version: i32,
    /// 启动时的提示信息，比如配置指向的库已不存在、回落到默认位置
    pub startup_notice: Option<String>,
}

/// 汇总当前的数据库状态
fn app_info(state: &AppState, app: &AppHandle) -> CommandResult<AppInfo> {
    let db = state.db.lock().unwrap();
    Ok(AppInfo {
        db_path: state.db_path.lock().unwrap().to_string_lossy().to_string(),
        default_db_path: default_db_path(app).to_string_lossy().to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        schema_version: db.schema_version()?,
        startup_notice: state.startup_notice.lock().unwrap().clone(),
    })
}

#[tauri::command]
pub fn get_app_info(app: AppHandle, state: State<AppState>) -> CommandResult<AppInfo> {
    app_info(&state, &app)
}

/// 切换数据库文件，立即生效。
///
/// 流程：先试着打开新库（打不开就直接报错，当前连接保持不动）→ 写入配置文件
/// → 替换内存里的连接。前端拿到结果后需要重新拉一遍数据。
#[tauri::command]
pub fn set_db_path(
    app: AppHandle,
    state: State<AppState>,
    path: String,
) -> CommandResult<AppInfo> {
    let raw = path.trim();
    if raw.is_empty() {
        return Err(CommandError {
            code: "VALIDATION_ERROR".into(),
            message: "数据库路径不能为空".into(),
        });
    }

    let new_path = PathBuf::from(raw);
    if !new_path.is_absolute() {
        return Err(CommandError {
            code: "VALIDATION_ERROR".into(),
            message: "请填写绝对路径，例如 D:\\data\\tasks.db".into(),
        });
    }
    if new_path.is_dir() {
        return Err(CommandError {
            code: "VALIDATION_ERROR".into(),
            message: "这是一个文件夹，请选择数据库文件本身".into(),
        });
    }
    if let Some(parent) = new_path.parent() {
        fs::create_dir_all(parent).map_err(|e| CommandError {
            code: "STORAGE_ERROR".into(),
            message: format!("创建目录失败：{e}"),
        })?;
    }

    // 先打开新库：文件不是 SQLite 库（或打不开）时这里就会失败，此时不改动当前状态
    let new_db = Database::new(&new_path).map_err(|e| CommandError {
        code: "STORAGE_ERROR".into(),
        message: format!("无法打开该数据库文件：{e}"),
    })?;

    config::save_db_path(&app, &new_path).map_err(|e| CommandError {
        code: "STORAGE_ERROR".into(),
        message: e,
    })?;

    *state.db.lock().unwrap() = new_db;
    *state.db_path.lock().unwrap() = new_path;
    *state.startup_notice.lock().unwrap() = None;

    app_info(&state, &app)
}

/// 恢复默认数据库位置（清掉配置并切回默认库）
#[tauri::command]
pub fn reset_db_path(app: AppHandle, state: State<AppState>) -> CommandResult<AppInfo> {
    let fallback = default_db_path(&app);
    let new_db = Database::new(&fallback).map_err(|e| CommandError {
        code: "STORAGE_ERROR".into(),
        message: format!("无法打开默认数据库：{e}"),
    })?;

    config::clear_db_path(&app);

    *state.db.lock().unwrap() = new_db;
    *state.db_path.lock().unwrap() = fallback;
    *state.startup_notice.lock().unwrap() = None;

    app_info(&state, &app)
}
