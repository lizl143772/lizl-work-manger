use std::fs;
use std::path::{Path, PathBuf};

const APP_IDENTIFIER: &str = "com.lizl.workmanager";
const DB_PATH_FILE: &str = "db_path.txt";

/// 应用配置目录（与 Tauri `app_config_dir()` 一致：`%APPDATA%\com.lizl.workmanager`）。
/// 可用 `WM_CONFIG_DIR` 覆盖（用于测试）。
pub fn app_config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("WM_CONFIG_DIR") {
        let p = PathBuf::from(dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join(APP_IDENTIFIER);
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join(APP_IDENTIFIER);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join(APP_IDENTIFIER);
    }
    PathBuf::from(".lizl-workmanager")
}

/// 应用数据目录（Windows 下与 `app_config_dir()` 同为 `%APPDATA%\com.lizl.workmanager`）。
pub fn app_data_dir() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join(APP_IDENTIFIER);
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join(APP_IDENTIFIER);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join(APP_IDENTIFIER);
    }
    PathBuf::from("data")
}

/// 默认数据库路径：`%APPDATA%\com.lizl.workmanager\data\tasks.db`。
pub fn default_release_db_path() -> PathBuf {
    app_data_dir().join("data").join("tasks.db")
}

/// 读取 `db_path.txt` 中的覆盖路径。
pub fn load_configured_db_path() -> Option<PathBuf> {
    let file = app_config_dir().join(DB_PATH_FILE);
    let raw = fs::read_to_string(file).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return None;
    }
    Some(path)
}

/// 统一解析数据库路径：
/// 1. 显式传入 `--db`
/// 2. 环境变量 `WM_DB_PATH`
/// 3. 设置页写入的 `db_path.txt`（仅当文件存在且为绝对路径时；若目标文件不存在则回落默认位置）
/// 4. 默认发布版路径 `%APPDATA%\com.lizl.workmanager\data\tasks.db`
pub fn resolve_app_db_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Some(env_val) = std::env::var_os("WM_DB_PATH") {
        let p = PathBuf::from(env_val);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Some(configured) = load_configured_db_path() {
        if configured.exists() {
            return configured;
        }
    }
    default_release_db_path()
}
