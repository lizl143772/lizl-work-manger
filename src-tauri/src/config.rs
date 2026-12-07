//! 数据库位置配置。
//!
//! 用户可以在设置页自选数据库文件，路径持久化在应用配置目录下的 `db_path.txt`；
//! 启动时优先使用该路径，没有配置（或配置指向的文件已不存在）才回落到默认位置。

use std::fs;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

/// 存放数据库路径的配置文件名（位于 app_config_dir 下）
const DB_PATH_FILE: &str = "db_path.txt";

fn config_file(app: &AppHandle) -> Option<PathBuf> {
    let dir = app.path().app_config_dir().ok()?;
    Some(dir.join(DB_PATH_FILE))
}

/// 读取用户保存的数据库路径。
/// 配置文件不存在、内容为空、路径不是绝对路径时都视为「没有配置」。
pub fn load_db_path(app: &AppHandle) -> Option<PathBuf> {
    load_db_path_from(&config_file(app)?)
}

/// 持久化用户选择的数据库路径
pub fn save_db_path(app: &AppHandle, path: &Path) -> Result<(), String> {
    let file = config_file(app).ok_or_else(|| "无法定位应用配置目录".to_string())?;
    save_db_path_to(&file, path)
}

/// 清除已保存的路径，下次启动回到默认位置
pub fn clear_db_path(app: &AppHandle) {
    if let Some(file) = config_file(app) {
        let _ = fs::remove_file(file);
    }
}

/// 从配置文件中读出数据库路径（与 Tauri 无关，方便单测）
fn load_db_path_from(file: &Path) -> Option<PathBuf> {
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

/// 把数据库路径写进配置文件（与 Tauri 无关，方便单测）
fn save_db_path_to(file: &Path, path: &Path) -> Result<(), String> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    fs::write(file, path.to_string_lossy().as_bytes()).map_err(|e| format!("写入配置失败：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个用例用独立的临时目录，避免互相干扰
    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lizl-db-config-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir.join("db_path.txt")
    }

    #[test]
    fn missing_config_file_means_no_path() {
        let file = temp_file("missing");
        assert_eq!(load_db_path_from(&file), None);
    }

    #[test]
    fn saved_path_round_trips() {
        let file = temp_file("roundtrip");
        let path = PathBuf::from(r"D:\data\tasks.db");
        save_db_path_to(&file, &path).unwrap();
        assert_eq!(load_db_path_from(&file), Some(path));
    }

    #[test]
    fn relative_path_is_ignored() {
        let file = temp_file("relative");
        save_db_path_to(&file, Path::new("data/tasks.db")).unwrap();
        assert_eq!(load_db_path_from(&file), None);
    }

    #[test]
    fn blank_content_means_no_path() {
        let file = temp_file("empty");
        fs::write(&file, "   \n").unwrap();
        assert_eq!(load_db_path_from(&file), None);
    }
}
