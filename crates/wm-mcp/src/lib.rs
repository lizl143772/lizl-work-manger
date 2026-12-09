//! 应用 MCP 服务端：标准 JSON-RPC 2.0 / MCP Streamable HTTP。
//!
//! 只监听 loopback（由调用方绑定 127.0.0.1），所有请求都要求 Bearer token，
//! 并校验 Host/Origin；工具调用统一走 `todo_core::WorkManagerService`。

pub mod http;
pub mod tools;

use std::sync::Arc;

use serde_json::{json, Value};

use todo_core::WorkManagerService;

const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] =
    &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

pub struct McpHandler {
    service: Arc<WorkManagerService>,
    server_name: String,
    server_version: String,
    direct_mode: bool,
}

impl McpHandler {
    pub fn new(service: Arc<WorkManagerService>) -> Self {
        Self {
            service,
            server_name: "lizl-work-manager".into(),
            server_version: env!("CARGO_PKG_VERSION").into(),
            direct_mode: false,
        }
    }

    /// 直连本地 SQLite 的 stdio MCP 模式：默认开放本地任务与 Agent 看板写工具，
    /// 且不强制要求调用方先传 data_space_id / expected_generation（若传入仍会校验）。
    pub fn new_direct(service: Arc<WorkManagerService>) -> Self {
        Self {
            service,
            server_name: "lizl-work-manager".into(),
            server_version: env!("CARGO_PKG_VERSION").into(),
            direct_mode: true,
        }
    }

    pub fn is_direct(&self) -> bool {
        self.direct_mode
    }

    pub fn service(&self) -> &Arc<WorkManagerService> {
        &self.service
    }

    /// 处理一行/一条 JSON-RPC 消息。返回 None 表示通知（无需响应）。
    pub fn handle_message(&self, raw: &str) -> Option<String> {
        let value: Value = match serde_json::from_str(raw) {
            Ok(v) => v,
            Err(e) => {
                return Some(error_response(
                    Value::Null,
                    -32700,
                    &format!("JSON 解析失败：{e}"),
                ))
            }
        };

        // 批量请求：逐个处理；全为通知时返回 None。
        if let Value::Array(items) = &value {
            let mut responses = Vec::new();
            for item in items {
                if let Some(resp) = self.handle_value(item) {
                    if let Ok(v) = serde_json::from_str::<Value>(&resp) {
                        responses.push(v);
                    }
                }
            }
            if responses.is_empty() {
                return None;
            }
            return Some(Value::Array(responses).to_string());
        }

        self.handle_value(&value)
    }

    fn handle_value(&self, value: &Value) -> Option<String> {
        let id = value.get("id").cloned();
        let method = match value.get("method").and_then(|v| v.as_str()) {
            Some(m) => m,
            None => {
                return Some(error_response(
                    id.unwrap_or(Value::Null),
                    -32600,
                    "缺少 method",
                ))
            }
        };

        // 通知：不返回响应。
        if id.is_none() {
            return None;
        }
        let id = id.unwrap();
        let params = value.get("params").cloned().unwrap_or(Value::Null);

        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => {
                let mut perms = self.service.mcp_config().permissions;
                if self.direct_mode {
                    perms.tasks_write_local = true;
                }
                Ok(json!({
                    "tools": tools::tool_definitions(&perms)
                }))
            }
            "tools/call" => self.tools_call(&params),
            "resources/list" => Ok(json!({"resources": []})),
            "resources/read" => self.resources_read(&params),
            other => Err((-32601, format!("未知方法：{other}"))),
        };

        match result {
            Ok(result) => Some(result_response(id, result)),
            Err((code, message)) => Some(error_response(id, code, &message)),
        }
    }

    fn initialize(&self, params: &Value) -> Value {
        let requested = params
            .get("protocolVersion")
            .and_then(|v| v.as_str())
            .unwrap_or(LATEST_PROTOCOL_VERSION);
        let version = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            LATEST_PROTOCOL_VERSION
        };
        json!({
            "protocolVersion": version,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "listChanged": false, "subscribe": false }
            },
            "serverInfo": {
                "name": self.server_name,
                "title": "lizl 待办管理",
                "version": self.server_version
            },
            "instructions": "这是本机 lizl 工作管理应用的应用 MCP。应用必须正在运行；写工具必须携带 data_space_id 与 expected_generation（先调用 wm_app_info 获取），读工具可省略但会返回当前身份。默认只读，写权限按用途在应用设置中分别授予。同步不是实时事件：关闭应用后不会继续同步。"
        })
    }

    fn tools_call(&self, params: &Value) -> Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| (-32602, "tools/call 缺少 name".to_string()))?
            .to_string();
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !arguments.is_object() {
            return Err((-32602, "arguments 必须是对象".into()));
        }
        tools::call_tool(self, tools::ToolCall { name, arguments }).map_err(|e| (e.code, e.message))
    }

    /// `resources/read`：只支持 `wm://tasks/<task_id>/attachments/<attachment_id>`。
    /// 与 `wm_get_attachment` 共用同一读取实现；本地图片与已受控拉取的站内图片
    /// 返回 blob，失败时返回带稳定错误码的协议错误（不伪装成断线）。
    fn resources_read(&self, params: &Value) -> Result<Value, (i64, String)> {
        let uri = params
            .get("uri")
            .and_then(|v| v.as_str())
            .ok_or_else(|| (-32602, "resources/read 缺少 uri".to_string()))?;
        let (task_id, attachment_id) = parse_attachment_uri(uri)
            .ok_or_else(|| (-32602, format!("不支持的资源 URI：{uri}")))?;
        let read = tools::read_attachment(&self.service, &task_id, &attachment_id, None)
            .map_err(|e| (-32602, format!("[{}] {}", e.code, e.message)))?;
        if let Some(err) = read.error {
            return Err((-32602, format!("[{}] {}", err.code, err.message)));
        }
        match read.data_base64 {
            Some(data) => Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": read.mime.clone().unwrap_or_else(|| "application/octet-stream".into()),
                    "blob": data
                }]
            })),
            None => {
                let mut text = read.message.clone();
                if let Some(url) = read.remote_url.as_deref() {
                    text.push_str(&format!("\n远程只读链接：{url}"));
                }
                Ok(json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "text/plain",
                        "text": text
                    }]
                }))
            }
        }
    }
}

/// 解析 `wm://tasks/<task_id>/attachments/<attachment_id>`。
fn parse_attachment_uri(uri: &str) -> Option<(String, String)> {
    let rest = uri.strip_prefix("wm://tasks/")?;
    let mut parts = rest.splitn(3, '/');
    let task_id = parts.next()?.trim();
    let kind = parts.next()?;
    let attachment_id = parts.next()?.trim();
    if task_id.is_empty() || kind != "attachments" || attachment_id.is_empty() {
        return None;
    }
    Some((task_id.to_string(), attachment_id.to_string()))
}

fn result_response(id: Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

fn error_response(id: Value, code: i64, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
    .to_string()
}
