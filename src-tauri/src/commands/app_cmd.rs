use serde::Serialize;
use std::fs;
use std::path::PathBuf;
use tauri::{AppHandle, State};

use crate::commands::{CommandError, CommandResult};
use crate::{config, default_db_path, AppState};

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
    /// 检测到的克隆库提示；不会自动修改任何库。
    pub clone_warning: Option<String>,
}

/// 汇总当前的数据库状态
fn app_info(state: &AppState, app: &AppHandle) -> CommandResult<AppInfo> {
    let info = state.service.info()?;
    Ok(AppInfo {
        db_path: info.db_path,
        default_db_path: default_db_path(app).to_string_lossy().to_string(),
        version: info.version,
        schema_version: info.schema_version,
        startup_notice: state.startup_notice.lock().unwrap().clone(),
        clone_warning: info.clone_warning,
    })
}

#[tauri::command]
pub fn get_app_info(app: AppHandle, state: State<AppState>) -> CommandResult<AppInfo> {
    app_info(&state, &app)
}

/// 切换数据库文件，立即生效。
///
/// 流程：先校验路径 → 由领域服务打开新库并整体替换数据空间（generation +1）
/// → 写入配置文件。写配置失败时切回原库并报错，保持可验证的原状态。
#[tauri::command]
pub fn set_db_path(
    app: AppHandle,
    state: State<AppState>,
    path: String,
    allow_clone_new_identity: Option<bool>,
) -> CommandResult<AppInfo> {
    let raw = path.trim();
    if raw.is_empty() {
        return Err(CommandError {
            code: "VALIDATION_ERROR".into(),
            message: "数据库路径不能为空".into(),
            retryable: false,
            operation_id: None,
            next_action: None,
        });
    }

    let new_path = PathBuf::from(raw);
    if !new_path.is_absolute() {
        return Err(CommandError {
            code: "VALIDATION_ERROR".into(),
            message: "请填写绝对路径，例如 D:\\data\\tasks.db".into(),
            retryable: false,
            operation_id: None,
            next_action: None,
        });
    }
    if new_path.is_dir() {
        return Err(CommandError {
            code: "VALIDATION_ERROR".into(),
            message: "这是一个文件夹，请选择数据库文件本身".into(),
            retryable: false,
            operation_id: None,
            next_action: None,
        });
    }
    if let Some(parent) = new_path.parent() {
        fs::create_dir_all(parent).map_err(|e| CommandError {
            code: "STORAGE_ERROR".into(),
            message: format!("创建目录失败：{e}"),
            retryable: false,
            operation_id: None,
            next_action: None,
        })?;
    }

    let previous = state.service.snapshot();
    state
        .service
        .switch_db_with_options(&new_path, allow_clone_new_identity.unwrap_or(false))?;
    if let Err(e) = config::save_db_path(&app, &new_path) {
        // 配置没写成功：切回原库，避免“运行在 B、下次启动 A”的割裂状态。
        let _ = state.service.switch_db(&previous.path);
        crate::refresh_mcp_instance(&app, &state);
        return Err(CommandError {
            code: "STORAGE_ERROR".into(),
            message: e,
            retryable: false,
            operation_id: None,
            next_action: None,
        });
    }
    *state.startup_notice.lock().unwrap() = None;
    crate::refresh_mcp_instance(&app, &state);

    app_info(&state, &app)
}

/// 用户明确确认后，为当前克隆库生成新的数据空间身份。
#[tauri::command]
pub fn regenerate_space_identity(app: AppHandle, state: State<AppState>) -> CommandResult<AppInfo> {
    state.service.regenerate_current_space_identity()?;
    crate::refresh_mcp_instance(&app, &state);
    app_info(&state, &app)
}

/// 恢复默认数据库位置（清掉配置并切回默认库）
#[tauri::command]
pub fn reset_db_path(app: AppHandle, state: State<AppState>) -> CommandResult<AppInfo> {
    let fallback = default_db_path(&app);
    let previous = state.service.snapshot();
    state.service.switch_db(&fallback)?;
    if let Err(e) = config::save_db_path(&app, &fallback) {
        let _ = state.service.switch_db(&previous.path);
        crate::refresh_mcp_instance(&app, &state);
        return Err(CommandError {
            code: "STORAGE_ERROR".into(),
            message: e,
            retryable: false,
            operation_id: None,
            next_action: None,
        });
    }
    *state.startup_notice.lock().unwrap() = None;
    crate::refresh_mcp_instance(&app, &state);

    app_info(&state, &app)
}
