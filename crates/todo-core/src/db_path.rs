use std::fs;
use std::path::{Path, PathBuf};

const APP_IDENTIFIER: &str = "com.lizl.workmanager";
const DB_PATH_FILE: &str = "db_path.txt";

#[derive(Debug, Clone, Default)]
pub struct DbResolveOptions<'a> {
    pub explicit_db: Option<&'a Path>,
    pub dev_mode: bool,
    pub init_new: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDbPath {
    pub path: PathBuf,
    pub source: &'static str,
}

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
    if let Some(dir) = std::env::var_os("WM_DATA_DIR") {
        let p = PathBuf::from(dir);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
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

/// 默认发布版数据库路径：`%APPDATA%\com.lizl.workmanager\data\tasks.db`。
pub fn default_release_db_path() -> PathBuf {
    app_data_dir().join("data").join("tasks.db")
}

/// 默认开发版数据库路径：查找当前目录或上级目录下的 `data/tasks.dev.db`。
pub fn default_dev_db_path() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let direct = cwd.join("data").join("tasks.dev.db");
    if direct.exists() {
        return direct;
    }
    let parent = cwd.join("..").join("data").join("tasks.dev.db");
    if parent.exists() {
        return parent;
    }
    direct
}

/// 读取 `db_path.txt` 中的覆盖路径。
/// 返回 `Ok(None)` 表示未配置；`Err` 表示配置内容无效（如相对路径）。
pub fn load_configured_db_path_checked() -> Result<Option<PathBuf>, String> {
    let file = app_config_dir().join(DB_PATH_FILE);
    if !file.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&file)
        .map_err(|e| format!("读取 {} 失败：{}", file.display(), e))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(format!(
            "{} 中的路径不是绝对路径：{}",
            file.display(),
            trimmed
        ));
    }
    Ok(Some(path))
}

pub fn load_configured_db_path() -> Option<PathBuf> {
    load_configured_db_path_checked().ok().flatten()
}

/// 严格解析数据库路径：
/// 1. 显式传入 `--db`
/// 2. 环境变量 `WM_DB_PATH`
/// 3. 设置页写入的 `db_path.txt`（指向缺失文件时报错拒绝，绝不静默回落默认库）
/// 4. `--dev` / `WM_MODE=dev` 使用 `data/tasks.dev.db`
/// 5. 默认发布版路径 `%APPDATA%\com.lizl.workmanager\data\tasks.db`
///
/// 除非显式传入 `init_new = true`（CLI `--init`），否则目标数据库文件必须已存在。
pub fn resolve_app_db_path_strict(opts: DbResolveOptions<'_>) -> Result<ResolvedDbPath, String> {
    let dev_mode = opts.dev_mode
        || std::env::var("WM_MODE")
            .map(|v| v.eq_ignore_ascii_case("dev"))
            .unwrap_or(false);

    if let Some(p) = opts.explicit_db {
        if !opts.init_new && !p.exists() {
            return Err(format!(
                "指定的数据库文件不存在：{}（如需初始化新库请加 --init）",
                p.display()
            ));
        }
        return Ok(ResolvedDbPath {
            path: p.to_path_buf(),
            source: "--db",
        });
    }

    if let Some(env_val) = std::env::var_os("WM_DB_PATH") {
        let p = PathBuf::from(env_val);
        if !p.as_os_str().is_empty() {
            if !opts.init_new && !p.exists() {
                return Err(format!(
                    "环境变量 WM_DB_PATH 指向的数据库不存在：{}（如需初始化新库请加 --init）",
                    p.display()
                ));
            }
            return Ok(ResolvedDbPath {
                path: p,
                source: "WM_DB_PATH",
            });
        }
    }

    if let Some(configured) = load_configured_db_path_checked()? {
        if !opts.init_new && !configured.exists() {
            return Err(format!(
                "db_path.txt 指向的数据库不存在：{}（为避免误写入其他库已拒绝；请核查设置、传入 --db 或加 --init）",
                configured.display()
            ));
        }
        return Ok(ResolvedDbPath {
            path: configured,
            source: "db_path.txt",
        });
    }

    if dev_mode {
        let dev_path = default_dev_db_path();
        if !opts.init_new && !dev_path.exists() {
            return Err(format!(
                "开发模式数据库不存在：{}（如需初始化新库请加 --init）",
                dev_path.display()
            ));
        }
        return Ok(ResolvedDbPath {
            path: dev_path,
            source: "dev",
        });
    }

    let release_path = default_release_db_path();
    if !opts.init_new && !release_path.exists() {
        return Err(format!(
            "默认数据库不存在：{}（如需初始化新库请加 --init，若要操作开发库请加 --dev）",
            release_path.display()
        ));
    }
    Ok(ResolvedDbPath {
        path: release_path,
        source: "release_default",
    })
}

pub fn resolve_app_db_path(explicit: Option<&Path>) -> PathBuf {
    resolve_app_db_path_strict(DbResolveOptions {
        explicit_db: explicit,
        dev_mode: false,
        init_new: true,
    })
    .map(|r| r.path)
    .unwrap_or_else(|_| default_release_db_path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use uuid::Uuid;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn strict_resolve_rejects_missing_explicit_and_missing_configured_paths() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("lizl-db-path-{}", Uuid::new_v4()));
        let cfg_dir = dir.join("cfg");
        let data_dir = dir.join("data");
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();

        std::env::set_var("WM_CONFIG_DIR", &cfg_dir);
        std::env::set_var("WM_DATA_DIR", &data_dir);
        std::env::remove_var("WM_DB_PATH");
        std::env::remove_var("WM_MODE");

        // 1. 缺失的 --db 默认拒绝，--init 才允许
        let missing_db = dir.join("missing.db");
        let err = resolve_app_db_path_strict(DbResolveOptions {
            explicit_db: Some(&missing_db),
            dev_mode: false,
            init_new: false,
        })
        .unwrap_err();
        assert!(err.contains("--init"));

        let ok = resolve_app_db_path_strict(DbResolveOptions {
            explicit_db: Some(&missing_db),
            dev_mode: false,
            init_new: true,
        })
        .unwrap();
        assert_eq!(ok.path, missing_db);
        assert_eq!(ok.source, "--db");

        // 2. db_path.txt 指向不存在文件时报错拒绝，绝不回落默认库
        let release_db = data_dir.join("data").join("tasks.db");
        fs::create_dir_all(release_db.parent().unwrap()).unwrap();
        fs::write(&release_db, b"").unwrap();
        let gone_target = dir.join("gone.db");
        fs::write(cfg_dir.join("db_path.txt"), gone_target.to_string_lossy().as_bytes()).unwrap();

        let err = resolve_app_db_path_strict(DbResolveOptions::default()).unwrap_err();
        assert!(err.contains("db_path.txt"));

        // 3. db_path.txt 指向存在文件时正常返回
        fs::write(&gone_target, b"").unwrap();
        let ok = resolve_app_db_path_strict(DbResolveOptions::default()).unwrap();
        assert_eq!(ok.path, gone_target);
        assert_eq!(ok.source, "db_path.txt");

        std::env::remove_var("WM_CONFIG_DIR");
        std::env::remove_var("WM_DATA_DIR");
        let _ = fs::remove_dir_all(&dir);
    }
}
