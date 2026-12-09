pub mod commands;
pub mod config;
pub mod mcp_settings;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{Emitter, Manager, RunEvent};
use todo_core::integrations::zentao::CliZenTaoAdapter;
use todo_core::{McpPermissions, McpRuntimeConfig, ServiceError, SyncInput, WorkManagerService};
use wm_mcp::McpHandler;

use mcp_settings::InstanceEntry;

pub struct McpRuntimeState {
    pub enabled: Arc<AtomicBool>,
    /// 按用途分开的写权限；服务端每次工具调用都从 service.mcp_config 读取校验。
    pub permissions: Arc<RwLock<McpPermissions>>,
    /// 只保存在本机，不通过命令返回明文。
    pub token: String,
    /// 实际监听的 (端口, URL)；端口被占用时会回落到临时端口。
    pub endpoint: Mutex<(u16, String)>,
    pub config_path: Option<PathBuf>,
    pub instance_id: String,
    pub app_mode: String,
    pub timeout_secs: Arc<AtomicU64>,
    pub legacy_allow_write_migrated: bool,
    /// 本实例的注册信息；切库/心跳时更新。
    pub entry: Arc<Mutex<InstanceEntry>>,
}

pub struct AppState {
    pub service: Arc<WorkManagerService>,
    /// 启动时的提示信息（例如配置指向的库已不存在、回落到默认位置）
    pub startup_notice: Mutex<Option<String>>,
    pub mcp: Arc<McpRuntimeState>,
    pub mcp_shutdown: Arc<AtomicBool>,
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 切库后立即刷新实例注册中的 data_space_id / 启用状态。
pub fn refresh_mcp_instance(app: &tauri::AppHandle, state: &AppState) {
    let (space_id, _) = state.service.space_identity();
    let enabled = state.mcp.enabled.load(Ordering::SeqCst);
    let (_port, url) = state.mcp.endpoint.lock().unwrap().clone();
    let mut entry = state.mcp.entry.lock().unwrap();
    entry.data_space_id = Some(space_id);
    entry.enabled = enabled;
    entry.url = url;
    entry.timeout_secs = state.mcp.timeout_secs.load(Ordering::SeqCst);
    let mut saved = entry.clone();
    saved.last_seen = now_unix();
    *entry = saved.clone();
    let _ = mcp_settings::upsert_instance(app, &saved);
}

/// 默认数据库位置。
///
/// - 开发版固定用仓库里的 `data/tasks.dev.db`
/// - 发布版放在应用数据目录下的 `data/tasks.db`
#[cfg_attr(debug_assertions, allow(unused_variables))]
pub fn default_db_path(app: &tauri::AppHandle) -> PathBuf {
    #[cfg(debug_assertions)]
    {
        PathBuf::from("../data/tasks.dev.db")
    }
    #[cfg(not(debug_assertions))]
    {
        let data_dir = app
            .path()
            .app_data_dir()
            .unwrap_or_else(|_| PathBuf::from("data"));
        let p = data_dir.join("data");
        fs::create_dir_all(&p).ok();
        p.join("tasks.db")
    }
}

/// 启动时使用的数据库路径：环境变量 `WM_DB_PATH` > 用户配置的 `db_path.txt` > 默认位置。
fn resolve_db_path(app: &tauri::AppHandle) -> (PathBuf, Option<String>) {
    if let Some(env_val) = std::env::var_os("WM_DB_PATH") {
        let p = PathBuf::from(env_val);
        if !p.as_os_str().is_empty() {
            return (p, None);
        }
    }
    if let Some(configured) = config::load_db_path(app) {
        if configured.exists() {
            return (configured, None);
        }
        return (
            default_db_path(app),
            Some(format!(
                "上次使用的数据库文件不存在，已回落到默认位置：{}",
                configured.to_string_lossy()
            )),
        );
    }
    (default_db_path(app), None)
}

/// 启动时安全打开数据库：克隆/不可确认/其他打开错误都不得先改写目标文件。
/// 失败时回落到默认库或应用配置目录下的 recovery.db，并把原因写进启动提示。
fn open_safe_service(
    app: &tauri::AppHandle,
    configured: PathBuf,
    configured_notice: Option<String>,
    adapter: Arc<dyn todo_core::ZenTaoAdapter>,
    registry_path: Option<PathBuf>,
) -> Result<(WorkManagerService, Option<String>), ServiceError> {
    match WorkManagerService::open_with_registry(
        &configured,
        adapter.clone(),
        registry_path.clone(),
    ) {
        Ok(service) => return Ok((service, configured_notice)),
        Err(err) => {
            let reason = err.message.clone();
            let mut fallbacks: Vec<PathBuf> = Vec::new();
            let default = default_db_path(app);
            if default != configured {
                fallbacks.push(default);
            }
            if let Some(dir) = app.path().app_config_dir().ok() {
                let recovery_dir = dir.join("data");
                let _ = fs::create_dir_all(&recovery_dir);
                fallbacks.push(recovery_dir.join("recovery.db"));
            }
            for fallback in fallbacks {
                if fallback == configured {
                    continue;
                }
                if let Some(parent) = fallback.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if let Ok(service) = WorkManagerService::open_with_registry(
                    &fallback,
                    adapter.clone(),
                    registry_path.clone(),
                ) {
                    let path_note = format!(
                        "配置的数据库未能安全打开（{}），当前已启动安全库 {}；原文件未被修改。请在设置页核查并明确处理克隆/路径后再切换。",
                        reason,
                        fallback.to_string_lossy()
                    );
                    let notice = match configured_notice {
                        Some(existing) => Some(format!("{}；{}", existing, path_note)),
                        None => Some(path_note),
                    };
                    return Ok((service, notice));
                }
            }
            Err(err)
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let (db_path, notice) = resolve_db_path(app.handle());

            if let Some(parent) = db_path.parent() {
                fs::create_dir_all(parent).unwrap_or(());
            }

            let adapter: Arc<dyn todo_core::ZenTaoAdapter> = Arc::new(CliZenTaoAdapter::new());
            let registry_path = app
                .path()
                .app_config_dir()
                .ok()
                .map(|d| d.join("space-registry.json"));
            let (service, startup_notice) = open_safe_service(
                app.handle(),
                db_path.clone(),
                notice,
                adapter,
                registry_path,
            )?;
            // 远端图片缓存：开发/正式分开，避免测试数据污染正式缓存。
            let cache_root = if cfg!(debug_assertions) {
                std::env::temp_dir().join("wm-remote-files-dev")
            } else {
                app.path()
                    .app_cache_dir()
                    .map(|dir| dir.join("remote-files"))
                    .unwrap_or_else(|_| std::env::temp_dir().join("wm-remote-files"))
            };
            service.set_remote_file_cache_root(cache_root);
            let _ = service.cleanup_remote_file_cache();
            let service = Arc::new(service);

            // 后台同步 / MCP 写入后通知页面刷新受影响视图。
            let handle = app.handle().clone();
            service.set_change_listener(Arc::new(move |reason| {
                let _ = handle.emit("wm:data-changed", reason.to_string());
            }));

            let shutdown = Arc::new(AtomicBool::new(false));

            // 外部进程（如独立 wm CLI / wm mcp）写入检测：每 2 秒检查 PRAGMA data_version，
            // 只有其他连接修改了数据库才递增，避免高频全量重查；切库时按 generation 重建基线，
            // 并复用 shutdown 信号在应用退出时干净结束。
            {
                let watch_service = service.clone();
                let watch_handle = app.handle().clone();
                let watch_shutdown = shutdown.clone();
                std::thread::spawn(move || {
                    let (_, mut last_gen) = watch_service.space_identity();
                    let mut last_ver = watch_service.data_version().unwrap_or(0);
                    loop {
                        std::thread::sleep(Duration::from_secs(2));
                        if watch_shutdown.load(Ordering::SeqCst) {
                            break;
                        }
                        let (_, cur_gen) = watch_service.space_identity();
                        if cur_gen != last_gen {
                            last_gen = cur_gen;
                            last_ver = watch_service.data_version().unwrap_or(0);
                            let _ = watch_handle.emit("wm:data-changed", "data-space-changed");
                            continue;
                        }
                        if let Ok(ver) = watch_service.data_version() {
                            if ver != last_ver {
                                last_ver = ver;
                                let _ = watch_handle.emit("wm:data-changed", "external-db-write");
                            }
                        }
                    }
                });
            }

            let app_mode = if cfg!(debug_assertions) {
                "development".to_string()
            } else {
                "release".to_string()
            };
            let prefs = mcp_settings::load_preferences(app.handle());
            let token = mcp_settings::load_or_create_token(app.handle());
            let instance_id = mcp_settings::new_instance_id(&app_mode);
            let snap = service.snapshot();
            let now = now_unix();

            let entry = InstanceEntry {
                instance_id: instance_id.clone(),
                pid: std::process::id(),
                app_mode: app_mode.clone(),
                data_space_id: Some(snap.space_id.clone()),
                url: String::new(),
                enabled: prefs.enabled,
                started_at: now,
                last_seen: now,
                timeout_secs: prefs.timeout_secs,
                path: String::new(),
            };
            let entry_arc = Arc::new(Mutex::new(entry));

            let enabled_flag = Arc::new(AtomicBool::new(prefs.enabled));
            let permissions_arc = Arc::new(RwLock::new(prefs.permissions.clone()));
            let mcp_state = Arc::new(McpRuntimeState {
                enabled: enabled_flag.clone(),
                permissions: permissions_arc.clone(),
                token: token.clone(),
                endpoint: Mutex::new((prefs.preferred_port, String::new())),
                config_path: mcp_settings::config_dir(app.handle()),
                instance_id: instance_id.clone(),
                app_mode: app_mode.clone(),
                timeout_secs: Arc::new(AtomicU64::new(prefs.timeout_secs)),
                legacy_allow_write_migrated: prefs.legacy_allow_write_migrated,
                entry: entry_arc.clone(),
            });

            service.set_mcp_config(McpRuntimeConfig {
                enabled: prefs.enabled,
                permissions: prefs.permissions.clone(),
                url: None,
                token_configured: true,
                instance_id: Some(instance_id.clone()),
            });

            let handler = Arc::new(McpHandler::new(service.clone()));
            match wm_mcp::http::start(
                handler,
                token.clone(),
                enabled_flag.clone(),
                shutdown.clone(),
                prefs.preferred_port,
            ) {
                Ok((port, _join)) => {
                    let url = format!("http://127.0.0.1:{}/mcp", port);
                    *mcp_state.endpoint.lock().unwrap() = (port, url.clone());
                    if let Ok(mut entry) = entry_arc.lock() {
                        entry.url = url.clone();
                        entry.last_seen = now_unix();
                        let _ = mcp_settings::upsert_instance(app.handle(), &entry);
                    }
                    service.set_mcp_config(McpRuntimeConfig {
                        enabled: prefs.enabled,
                        permissions: prefs.permissions.clone(),
                        url: Some(url),
                        token_configured: true,
                        instance_id: Some(instance_id.clone()),
                    });
                }
                Err(e) => {
                    eprintln!("[wm-mcp] 无法启动 loopback MCP：{e}");
                }
            }

            // 每 30 秒刷新实例心跳与当前数据空间，桥据此判断实例是否仍存活。
            {
                let hb_service = service.clone();
                let hb_entry = entry_arc.clone();
                let hb_app = app.handle().clone();
                let hb_enabled = enabled_flag.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(30));
                    let (space_id, _) = hb_service.space_identity();
                    if let Ok(mut entry) = hb_entry.lock() {
                        entry.data_space_id = Some(space_id);
                        entry.enabled = hb_enabled.load(Ordering::SeqCst);
                        entry.last_seen = now_unix();
                        mcp_settings::heartbeat(&hb_app, &entry);
                    }
                });
            }

            // 应用运行时每 5 分钟（可配置）同步一次；失败退避；单作业。
            let scheduler_service = service.clone();
            std::thread::spawn(move || run_sync_scheduler(scheduler_service));

            app.manage(AppState {
                service,
                startup_notice: Mutex::new(startup_notice),
                mcp: mcp_state,
                mcp_shutdown: shutdown,
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::task_cmd::list_tasks,
            commands::task_cmd::list_subtasks,
            commands::task_cmd::get_task,
            commands::task_cmd::get_task_content,
            commands::task_cmd::adopt_remote_content,
            commands::task_cmd::get_task_attachment,
            commands::task_cmd::create_task,
            commands::task_cmd::update_task_status,
            commands::task_cmd::update_task_priority,
            commands::task_cmd::update_task_details,
            commands::task_cmd::move_task,
            commands::task_cmd::delete_task,
            commands::task_cmd::restore_task,
            commands::task_cmd::get_daily_activity,
            commands::task_cmd::list_deleted_tasks,
            commands::task_cmd::purge_task,
            commands::task_cmd::purge_deleted_tasks,
            commands::task_cmd::purge_expired_deleted_tasks,
            commands::task_cmd::get_task_stats,
            commands::task_cmd::list_agents,
            commands::task_cmd::list_task_activities,
            commands::task_cmd::list_agent_activities,
            commands::task_cmd::list_my_todo_tasks,
            commands::project_cmd::list_projects,
            commands::project_cmd::create_project,
            commands::project_cmd::update_project,
            commands::project_cmd::archive_project,
            commands::project_cmd::delete_project,
            commands::project_cmd::get_task_counts,
            commands::password_cmd::list_passwords,
            commands::password_cmd::create_password,
            commands::password_cmd::update_password,
            commands::password_cmd::delete_password,
            commands::password_cmd::list_password_categories,
            commands::app_cmd::get_app_info,
            commands::app_cmd::set_db_path,
            commands::app_cmd::reset_db_path,
            commands::app_cmd::regenerate_space_identity,
            commands::integration_cmd::get_integration_config,
            commands::integration_cmd::probe_zentao_cli,
            commands::integration_cmd::probe_integration_site,
            commands::integration_cmd::create_integration_site,
            commands::integration_cmd::update_integration_site,
            commands::integration_cmd::delete_integration_site,
            commands::integration_cmd::list_zentao_executions,
            commands::integration_cmd::get_zentao_context,
            commands::integration_cmd::run_sync,
            commands::integration_cmd::get_sync_status,
            commands::integration_cmd::prepare_publish,
            commands::integration_cmd::publish_task,
            commands::integration_cmd::bind_remote_task,
            commands::integration_cmd::list_operations,
            commands::integration_cmd::get_operation,
            commands::integration_cmd::resolve_unknown_operation,
            commands::integration_cmd::get_service_app_info,
            commands::integration_cmd::get_mcp_status,
            commands::integration_cmd::set_mcp_config,
            commands::integration_cmd::open_external_url,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            if let RunEvent::Exit = event {
                if let Some(state) = app_handle.try_state::<AppState>() {
                    state.mcp_shutdown.store(true, Ordering::SeqCst);
                    mcp_settings::remove_instance(app_handle, &state.mcp.instance_id);
                }
            }
        });
}

/// 运行期同步调度：启动 5 秒后补拉一次，之后按范围间隔（默认 5 分钟）轮询；
/// 失败指数退避（上限 30 分钟），单作业由服务层保证。
fn run_sync_scheduler(service: Arc<WorkManagerService>) {
    std::thread::sleep(Duration::from_secs(5));
    let mut failures: u32 = 0;
    loop {
        let status = service.sync_status();
        let Some(scope) = status.scope.clone() else {
            // 尚未配置站点/范围：稍后再看，不让线程空转。
            std::thread::sleep(Duration::from_secs(60));
            continue;
        };
        if !scope.enabled {
            std::thread::sleep(Duration::from_secs(60));
            continue;
        }
        let base = Duration::from_secs((scope.interval_minutes.max(1) as u64) * 60);
        let outcome = service.sync_now(SyncInput {
            site_id: None,
            scope_id: Some(scope.id.clone()),
            mode: Some("full".into()),
            data_space_id: None,
            expected_generation: None,
        });
        match outcome {
            Ok(o) if o.state == "succeeded" => {
                failures = 0;
                std::thread::sleep(base);
            }
            Ok(_) => {
                failures = failures.saturating_add(1);
                std::thread::sleep(backoff(base, failures));
            }
            Err(e) if e.code == "VALIDATION_ERROR" || e.code == "NOT_FOUND" => {
                std::thread::sleep(Duration::from_secs(60));
            }
            Err(e) if e.code == "SYNC_IN_PROGRESS" => {
                // 手动同步正在进行：不把它算作失败退避。
                std::thread::sleep(Duration::from_secs(30));
            }
            Err(_) => {
                failures = failures.saturating_add(1);
                std::thread::sleep(backoff(base, failures));
            }
        }
    }
}

fn backoff(base: Duration, failures: u32) -> Duration {
    let multiplier = 1u64 << failures.min(4);
    let secs = (base.as_secs() * multiplier).min(1800).max(30);
    // ±20% 抖动，避免多实例同时重试（实际范围与注释一致）。
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0) as i64;
    let jitter_pct = (nanos % 41) - 20; // -20..=20
    let adjusted = (secs as i64 + secs as i64 * jitter_pct / 100).max(30);
    Duration::from_secs(adjusted as u64)
}
