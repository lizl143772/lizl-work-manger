//! 应用 MCP 的本地配置：启停、写权限、loopback 端口与 Bearer token。
//!
//! 配置写到 Tauri app_config_dir 下的 `mcp.json`，stdio 桥读取同一个文件。
//! token 只保存在本机用户配置目录，不进入仓库、不写日志、不通过命令返回明文。

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

pub const DEFAULT_MCP_PORT: u16 = 47831;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct McpFileConfig {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_write: bool,
    pub token: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub url: String,
}

fn default_enabled() -> bool {
    true
}

fn default_port() -> u16 {
    DEFAULT_MCP_PORT
}

impl McpFileConfig {
    fn new() -> Self {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        Self {
            enabled: true,
            allow_write: false,
            token,
            port: DEFAULT_MCP_PORT,
            url: format!("http://127.0.0.1:{}/mcp", DEFAULT_MCP_PORT),
        }
    }
}

pub fn config_file(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|dir| dir.join("mcp.json"))
}

/// 读取已有配置；缺失或损坏时生成新 token（损坏的旧文件会被覆盖）。
pub fn load_or_create(app: &AppHandle) -> McpFileConfig {
    if let Some(path) = config_file(app) {
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<McpFileConfig>(&raw) {
                if cfg.token.trim().is_empty() {
                    cfg.token = McpFileConfig::new().token;
                }
                if cfg.url.trim().is_empty() {
                    cfg.url = format!("http://127.0.0.1:{}/mcp", cfg.port);
                }
                return cfg;
            }
        }
    }
    let cfg = McpFileConfig::new();
    let _ = save(app, &cfg);
    cfg
}

pub fn save(app: &AppHandle, cfg: &McpFileConfig) -> Result<(), String> {
    let path = config_file(app).ok_or_else(|| "无法定位应用配置目录".to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败：{e}"))?;
    }
    let raw = serde_json::to_string_pretty(cfg).map_err(|e| format!("配置序列化失败：{e}"))?;
    fs::write(&path, raw).map_err(|e| format!("写入 MCP 配置失败：{e}"))
}
