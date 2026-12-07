pub mod commands;
pub mod config;

use tauri::Manager;
use std::sync::Mutex;
use todo_core::Database;
use std::fs;
use std::path::PathBuf;

pub struct AppState {
    pub db: Mutex<Database>,
    /// 当前数据库文件路径，可在设置页切换
    pub db_path: Mutex<PathBuf>,
    /// 启动时的提示信息（例如配置指向的库已不存在、回落到默认位置）
    pub startup_notice: Mutex<Option<String>>,
}

/// 默认数据库位置。
///
/// - 开发版固定用仓库里的 `data/tasks.dev.db`，边开发边用真实数据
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

/// 启动时使用的数据库路径：用户配置的优先，其次默认位置。
///
/// 配置指向的文件已经不存在时回落到默认位置 —— 与其让用户对着一个空库
/// 以为数据丢了，不如先用默认库并把这件事在设置页里说清楚。
fn resolve_db_path(app: &tauri::AppHandle) -> (PathBuf, Option<String>) {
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

            let db = Database::new(&db_path).expect("Failed to initialize database");
            app.manage(AppState {
                db: Mutex::new(db),
                db_path: Mutex::new(db_path),
                startup_notice: Mutex::new(notice),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::task_cmd::list_tasks,
            commands::task_cmd::list_subtasks,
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
