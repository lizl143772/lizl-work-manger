use std::sync::atomic::Ordering;

use serde::Serialize;
use tauri::{AppHandle, State};

use crate::commands::CommandResult;
use crate::mcp_settings::{save, McpFileConfig};
use crate::AppState;
use todo_core::models::integration::{
    BindRemoteTaskInput, BindRemoteTaskResult, CliProbe, ExecutionInfo, IntegrationConfig,
    IntegrationSiteInput, OperationInfo, PreparePublishInput, PublishInput, PublishPreview,
    PublishResult, SiteConfig, SyncInput, SyncOutcome, SyncStatus, ZenTaoContext,
};
use todo_core::{McpRuntimeConfig, ServiceAppInfo};

// ---------- 外部链接 ----------

/// 用系统默认浏览器打开禅道任务页。只允许 http/https，避免任意协议。
#[allow(deprecated)]
#[tauri::command]
pub fn open_external_url(app: AppHandle, url: String) -> CommandResult<()> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(crate::commands::CommandError {
            code: "VALIDATION_ERROR".into(),
            message: "只允许打开 http/https 链接".into(),
            retryable: false,
            operation_id: None,
            next_action: None,
        });
    }
    use tauri_plugin_shell::ShellExt;
    app.shell()
        .open(trimmed.to_string(), None)
        .map_err(|e| crate::commands::CommandError {
            code: "STORAGE_ERROR".into(),
            message: format!("打开链接失败：{e}"),
            retryable: false,
            operation_id: None,
            next_action: None,
        })?;
    Ok(())
}

// ---------- 集成设置 ----------

#[tauri::command]
pub fn get_integration_config(state: State<AppState>) -> CommandResult<IntegrationConfig> {
    Ok(state.service.integration_config()?)
}

#[tauri::command]
pub fn probe_zentao_cli(state: State<AppState>) -> CommandResult<CliProbe> {
    Ok(state.service.probe_cli()?)
}

#[tauri::command]
pub fn create_integration_site(
    state: State<AppState>,
    input: IntegrationSiteInput,
) -> CommandResult<SiteConfig> {
    Ok(state.service.create_site(input)?)
}

#[tauri::command]
pub fn update_integration_site(
    state: State<AppState>,
    site_id: String,
    input: IntegrationSiteInput,
) -> CommandResult<SiteConfig> {
    Ok(state.service.update_site(&site_id, input)?)
}

#[tauri::command]
pub fn delete_integration_site(state: State<AppState>, site_id: String) -> CommandResult<()> {
    Ok(state.service.delete_site(&site_id)?)
}

#[tauri::command]
pub fn list_zentao_executions(
    state: State<AppState>,
    site_id: String,
) -> CommandResult<Vec<ExecutionInfo>> {
    Ok(state.service.list_executions(&site_id)?)
}

#[tauri::command]
pub fn get_zentao_context(
    state: State<AppState>,
    site_id: String,
    execution_id: i64,
) -> CommandResult<ZenTaoContext> {
    Ok(state.service.get_zentao_context(&site_id, execution_id)?)
}

// ---------- 同步 ----------

#[tauri::command]
pub fn run_sync(state: State<AppState>, input: SyncInput) -> CommandResult<SyncOutcome> {
    Ok(state.service.sync_now(input)?)
}

#[tauri::command]
pub fn get_sync_status(state: State<AppState>) -> CommandResult<SyncStatus> {
    Ok(state.service.sync_status())
}

// ---------- 发布 ----------

#[tauri::command]
pub fn prepare_publish(
    state: State<AppState>,
    input: PreparePublishInput,
) -> CommandResult<PublishPreview> {
    Ok(state.service.prepare_publish(input)?)
}

#[tauri::command]
pub fn publish_task(state: State<AppState>, input: PublishInput) -> CommandResult<PublishResult> {
    Ok(state.service.publish_task(input)?)
}

#[tauri::command]
pub fn bind_remote_task(
    state: State<AppState>,
    input: BindRemoteTaskInput,
) -> CommandResult<BindRemoteTaskResult> {
    Ok(state.service.bind_remote_task(input)?)
}

#[tauri::command]
pub fn list_operations(
    state: State<AppState>,
    limit: Option<u32>,
) -> CommandResult<Vec<OperationInfo>> {
    Ok(state.service.list_operations(limit.unwrap_or(50))?)
}

#[tauri::command]
pub fn get_operation(
    state: State<AppState>,
    operation_id: String,
) -> CommandResult<Option<OperationInfo>> {
    Ok(state.service.get_operation(&operation_id)?)
}

#[tauri::command]
pub fn get_service_app_info(state: State<AppState>) -> CommandResult<ServiceAppInfo> {
    Ok(state.service.info()?)
}

// ---------- MCP 设置 ----------

#[derive(Serialize)]
pub struct McpStatus {
    pub enabled: bool,
    pub allow_write: bool,
    pub port: u16,
    pub url: String,
    /// 只说明 token 已配置，不返回明文。
    pub token_configured: bool,
    pub config_path: String,
}

fn mcp_status(state: &AppState) -> McpStatus {
    let (port, url) = state.mcp.endpoint.lock().unwrap().clone();
    McpStatus {
        enabled: state.mcp.enabled.load(Ordering::SeqCst),
        allow_write: state.mcp.allow_write.load(Ordering::SeqCst),
        port,
        url,
        token_configured: !state.mcp.token.trim().is_empty(),
        config_path: state
            .mcp
            .config_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default(),
    }
}

#[tauri::command]
pub fn get_mcp_status(state: State<AppState>) -> CommandResult<McpStatus> {
    Ok(mcp_status(&state))
}

#[tauri::command]
pub fn set_mcp_config(
    app: AppHandle,
    state: State<AppState>,
    enabled: bool,
    allow_write: bool,
) -> CommandResult<McpStatus> {
    state.mcp.enabled.store(enabled, Ordering::SeqCst);
    state.mcp.allow_write.store(allow_write, Ordering::SeqCst);

    let (port, url) = state.mcp.endpoint.lock().unwrap().clone();
    let file_cfg = McpFileConfig {
        enabled,
        allow_write,
        token: state.mcp.token.clone(),
        port,
        url: url.clone(),
    };
    save(&app, &file_cfg).map_err(|e| crate::commands::CommandError {
        code: "STORAGE_ERROR".into(),
        message: e,
        retryable: false,
        operation_id: None,
        next_action: None,
    })?;

    state.service.set_mcp_config(McpRuntimeConfig {
        enabled,
        allow_write,
        url: Some(url),
        token_configured: !state.mcp.token.trim().is_empty(),
    });

    Ok(mcp_status(&state))
}
