//! 应用 MCP 的本地配置与实例注册。
//!
//! 设计目标（r2 审查 4.6 / 7）：
//! - 首选项（启停、分项权限、超时、端口）独立于实例，避免多实例互相覆盖；
//! - token 与会话无关，稳定保存在本机文件，不进入实例索引；
//! - 每个运行中的实例写自己的 `mcp-instances/<id>.json` 与心跳；
//! - `mcp.json` 只作为实例索引（不含 token），桥在多个候选时不会静默选最后写入者；
//! - 兼容旧版单文件 `mcp.json`（含 allow_write/token/url）并做安全迁移：
//!   旧 allow_write 只迁移为“本地任务写”，绝不隐式打开远端发布/同步。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use todo_core::McpPermissions;

pub const DEFAULT_MCP_PORT: u16 = 47831;
pub const DEFAULT_TIMEOUT_SECS: u64 = 300;
const INSTANCE_STALE_SECS: u64 = 90;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpPreferences {
    pub enabled: bool,
    #[serde(default)]
    pub permissions: McpPermissions,
    pub timeout_secs: u64,
    pub preferred_port: u16,
    #[serde(default)]
    pub legacy_allow_write_migrated: bool,
}

impl Default for McpPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            permissions: McpPermissions::none(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            preferred_port: DEFAULT_MCP_PORT,
            legacy_allow_write_migrated: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstanceEntry {
    pub instance_id: String,
    pub pid: u32,
    pub app_mode: String,
    pub data_space_id: Option<String>,
    pub url: String,
    pub enabled: bool,
    pub started_at: u64,
    pub last_seen: u64,
    pub timeout_secs: u64,
    /// 实例文件绝对路径，桥可直接读取。
    pub path: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct InstanceIndex {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    updated_at: u64,
    #[serde(default)]
    instances: Vec<InstanceEntry>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn config_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path().app_config_dir().ok()
}

pub fn preferences_file(app: &AppHandle) -> Option<PathBuf> {
    config_dir(app).map(|d| d.join("mcp-preferences.json"))
}

fn token_file(app: &AppHandle) -> Option<PathBuf> {
    config_dir(app).map(|d| d.join("mcp-token.txt"))
}

fn index_file(app: &AppHandle) -> Option<PathBuf> {
    config_dir(app).map(|d| d.join("mcp.json"))
}

pub fn instances_dir(app: &AppHandle) -> Option<PathBuf> {
    config_dir(app).map(|d| d.join("mcp-instances"))
}

pub fn instance_file(app: &AppHandle, instance_id: &str) -> Option<PathBuf> {
    instances_dir(app).map(|d| d.join(format!("{instance_id}.json")))
}

pub fn new_instance_id(app_mode: &str) -> String {
    format!(
        "{}-{}-{}",
        app_mode,
        std::process::id(),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

fn sanitize_path(path: &Path) -> String {
    path.to_string_lossy().to_string()
}

fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败：{e}"))?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, content).map_err(|e| format!("写入失败：{e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("替换文件失败：{e}"))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 读取首选项；兼容旧版单文件 mcp.json。
pub fn load_preferences(app: &AppHandle) -> McpPreferences {
    if let Some(path) = preferences_file(app) {
        if let Some(mut prefs) = read_json::<McpPreferences>(&path) {
            if prefs.timeout_secs == 0 {
                prefs.timeout_secs = DEFAULT_TIMEOUT_SECS;
            }
            if prefs.preferred_port == 0 {
                prefs.preferred_port = DEFAULT_MCP_PORT;
            }
            return prefs;
        }
    }

    // 旧版 mcp.json：{enabled, allow_write, token, port, url}
    let mut prefs = McpPreferences::default();
    if let Some(index) = index_file(app) {
        if let Some(value) = read_json::<serde_json::Value>(&index) {
            if let Some(legacy) = preferences_from_legacy(&value) {
                prefs = legacy;
                if let Some(token) = value.get("token").and_then(|v| v.as_str()) {
                    if let Some(token_path) = token_file(app) {
                        let _ = write_atomic(&token_path, token.trim());
                    }
                }
            }
        }
    }
    let _ = save_preferences(app, &prefs);
    prefs
}

/// 旧版平铺配置 → 首选项。旧 `allow_write` 只迁移为本地任务写，
/// 绝不隐式打开同步/发布/解除未知；索引文件（含 instances）不当作旧配置。
fn preferences_from_legacy(value: &serde_json::Value) -> Option<McpPreferences> {
    if value.get("instances").is_some() {
        return None;
    }
    if value.get("enabled").is_none()
        && value.get("allow_write").is_none()
        && value.get("permissions").is_none()
    {
        return None;
    }
    let mut prefs = McpPreferences::default();
    prefs.enabled = value
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let port = value
        .get("port")
        .and_then(|v| v.as_u64())
        .map(|v| v as u16)
        .unwrap_or(DEFAULT_MCP_PORT);
    prefs.preferred_port = if port == 0 { DEFAULT_MCP_PORT } else { port };
    if let Some(permissions) = value.get("permissions") {
        if let Ok(perms) = serde_json::from_value::<McpPermissions>(permissions.clone()) {
            prefs.permissions = perms;
        }
    } else if value
        .get("allow_write")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        prefs.permissions.tasks_write_local = true;
        prefs.legacy_allow_write_migrated = true;
    }
    Some(prefs)
}

pub fn save_preferences(app: &AppHandle, prefs: &McpPreferences) -> Result<(), String> {
    let path = preferences_file(app).ok_or_else(|| "无法定位应用配置目录".to_string())?;
    let raw = serde_json::to_string_pretty(prefs).map_err(|e| format!("配置序列化失败：{e}"))?;
    write_atomic(&path, &raw)
}

/// 稳定的本机 Bearer token；与会话实例无关。
pub fn load_or_create_token(app: &AppHandle) -> String {
    if let Some(path) = token_file(app) {
        if let Ok(raw) = fs::read_to_string(&path) {
            let token = raw.trim();
            if !token.is_empty() {
                return token.to_string();
            }
        }
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    if let Some(path) = token_file(app) {
        let _ = write_atomic(&path, &token);
    }
    token
}

fn read_index(app: &AppHandle) -> InstanceIndex {
    if let Some(path) = index_file(app) {
        if let Some(index) = read_json::<InstanceIndex>(&path) {
            if index.version >= 2 {
                return index;
            }
        }
    }
    InstanceIndex {
        version: 2,
        updated_at: now_unix(),
        instances: Vec::new(),
    }
}

fn write_index(app: &AppHandle, mut index: InstanceIndex) -> Result<(), String> {
    let path = index_file(app).ok_or_else(|| "无法定位应用配置目录".to_string())?;
    index.version = 2;
    index.updated_at = now_unix();
    index
        .instances
        .sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
    let raw = serde_json::to_string_pretty(&index).map_err(|e| format!("索引序列化失败：{e}"))?;
    write_atomic(&path, &raw)
}

/// 登记/更新本实例：写实例文件并刷新索引。
pub fn upsert_instance(app: &AppHandle, entry: &InstanceEntry) -> Result<(), String> {
    let path =
        instance_file(app, &entry.instance_id).ok_or_else(|| "无法定位实例目录".to_string())?;
    let mut saved = entry.clone();
    saved.path = sanitize_path(&path);
    let raw = serde_json::to_string_pretty(&saved).map_err(|e| format!("实例序列化失败：{e}"))?;
    write_atomic(&path, &raw)?;

    let mut index = read_index(app);
    index
        .instances
        .retain(|i| i.instance_id != saved.instance_id);
    index.instances.push(saved);
    write_index(app, index)
}

pub fn heartbeat(app: &AppHandle, entry: &InstanceEntry) {
    let mut updated = entry.clone();
    updated.last_seen = now_unix();
    let _ = upsert_instance(app, &updated);
}

pub fn remove_instance(app: &AppHandle, instance_id: &str) {
    if let Some(path) = instance_file(app, instance_id) {
        let _ = fs::remove_file(path);
    }
    let mut index = read_index(app);
    index.instances.retain(|i| i.instance_id != instance_id);
    let _ = write_index(app, index);
}

/// 当前索引中的实例（含心跳时间）。桥用自己的规则过滤 stale。
pub fn list_instances(app: &AppHandle) -> Vec<InstanceEntry> {
    let mut index = read_index(app);
    // 目录中可能已有实例文件但索引尚未刷新；以实例文件为准补齐。
    if let Some(dir) = instances_dir(app) {
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Some(mut inst) = read_json::<InstanceEntry>(&entry.path()) {
                    inst.path = sanitize_path(&entry.path());
                    if !index
                        .instances
                        .iter()
                        .any(|i| i.instance_id == inst.instance_id)
                    {
                        index.instances.push(inst);
                    }
                }
            }
        }
    }
    index
        .instances
        .into_iter()
        .filter(|i| now_unix().saturating_sub(i.last_seen) <= INSTANCE_STALE_SECS)
        .collect()
}

/// 测试/诊断：返回所有实例文件，包括 stale。
pub fn list_all_instances(app: &AppHandle) -> Vec<InstanceEntry> {
    read_index(app).instances
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_allow_write_only_grants_local_task_write() {
        let prefs = preferences_from_legacy(&serde_json::json!({
            "enabled": true,
            "allow_write": true,
            "token": "t",
            "port": 47831,
            "url": "http://127.0.0.1:47831/mcp"
        }))
        .expect("旧版配置");
        assert!(prefs.enabled);
        assert!(prefs.legacy_allow_write_migrated);
        assert!(prefs.permissions.tasks_write_local);
        assert!(!prefs.permissions.sync_run, "不得隐式打开同步");
        assert!(!prefs.permissions.zentao_publish, "不得隐式打开发布");
        assert!(!prefs.permissions.resolve_unknown, "不得隐式打开解除");
    }

    #[test]
    fn index_file_is_not_treated_as_legacy_preferences() {
        assert!(preferences_from_legacy(&serde_json::json!({
            "version": 2,
            "instances": []
        }))
        .is_none());
    }
}
