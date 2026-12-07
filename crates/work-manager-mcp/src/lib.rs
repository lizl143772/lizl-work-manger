//! stdio → loopback HTTP 桥。
//!
//! 本进程**不打开 SQLite**，只把 stdin 的 JSON-RPC 消息转发给正在运行的
//! Tauri 应用内的 loopback MCP 服务；应用未启动时返回清晰的 APP_UNAVAILABLE。
//! stdout 只输出协议消息，日志一律写 stderr。
//!
//! 多实例：默认读取 `mcp.json` 实例索引；若同时存在多个存活实例，**不会
//! 静默选最后写入者**，而是要求用 `WM_MCP_INSTANCE=<id>` 或 `WM_MCP_CONFIG=<file>`
//! 明确选择。

use std::io::{BufRead, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DEFAULT_TIMEOUT_SECS: u64 = 300;
const INSTANCE_STALE_SECS: u64 = 90;

#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub url: String,
    pub token: String,
    pub enabled: bool,
    pub timeout_secs: u64,
    pub instance_id: Option<String>,
}

impl BridgeConfig {
    pub fn mcp_endpoint(&self) -> String {
        let base = self.url.trim_end_matches('/');
        if base.ends_with("/mcp") {
            base.to_string()
        } else {
            format!("{base}/mcp")
        }
    }
}

#[derive(Clone, Debug)]
pub struct BridgeError {
    pub code: i64,
    pub message: String,
}

impl BridgeError {
    fn unavailable(message: impl Into<String>) -> Self {
        Self {
            code: -32002,
            message: format!("APP_UNAVAILABLE：{}", message.into()),
        }
    }

    fn timeout(message: impl Into<String>) -> Self {
        Self {
            code: -32004,
            message: format!("MCP_CLIENT_TIMEOUT：{}", message.into()),
        }
    }

    fn protocol(message: impl Into<String>) -> Self {
        Self {
            code: -32005,
            message: message.into(),
        }
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 应用配置目录：`%APPDATA%/com.lizl.workmanager`（可用 `WM_MCP_CONFIG_DIR` 覆盖）。
pub fn config_dir_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("WM_MCP_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("com.lizl.workmanager");
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg).join("com.lizl.workmanager");
    }
    PathBuf::from(".lizl-workmanager")
}

/// 显式配置文件；保留给高级用户/测试。
pub fn config_file_path() -> PathBuf {
    if let Some(path) = std::env::var_os("WM_MCP_CONFIG") {
        return PathBuf::from(path);
    }
    config_dir_path().join("mcp.json")
}

fn read_json(path: &Path) -> Result<serde_json::Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("无法读取 {}（{}）", path.display(), e))?;
    serde_json::from_str(&raw).map_err(|e| format!("{} 格式无效：{e}", path.display()))
}

fn read_token_file(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("mcp-token.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn env_timeout() -> Option<u64> {
    std::env::var("WM_MCP_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v >= 1)
}

/// 从实例/旧版配置对象构造桥配置。token 优先环境变量，其次对象内（旧版），
/// 最后读稳定 token 文件。
fn config_from_value(value: &serde_json::Value, dir: &Path) -> Result<BridgeConfig, String> {
    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .trim()
        .to_string();
    if url.is_empty() {
        return Err("实例没有可用的 MCP URL（应用可能未成功启动 loopback 服务）".into());
    }
    let enabled = value
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let timeout_secs = env_timeout()
        .or_else(|| value.get("timeout_secs").and_then(|v| v.as_u64()))
        .filter(|v| *v >= 1)
        .unwrap_or(DEFAULT_TIMEOUT_SECS);
    let token = std::env::var("WM_MCP_TOKEN")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            value
                .get("token")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| read_token_file(dir))
        .ok_or_else(|| "MCP 配置缺少 token（应用可能尚未启动）".to_string())?;
    let instance_id = value
        .get("instance_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    Ok(BridgeConfig {
        url,
        token,
        enabled,
        timeout_secs,
        instance_id,
    })
}

fn instance_file_for(dir: &Path, instance_id: &str) -> PathBuf {
    dir.join("mcp-instances")
        .join(format!("{instance_id}.json"))
}

/// 读取桥接配置：
/// 1. `WM_MCP_URL` + `WM_MCP_TOKEN`（测试/高级用户直接指定）；
/// 2. `WM_MCP_CONFIG` 明确文件；
/// 3. `WM_MCP_INSTANCE` 明确实例；
/// 4. `mcp.json` 实例索引（多实例时必须明确选择）。
pub fn load_config() -> Result<BridgeConfig, String> {
    let dir = config_dir_path();

    if let (Ok(url), Ok(token)) = (std::env::var("WM_MCP_URL"), std::env::var("WM_MCP_TOKEN")) {
        if !url.trim().is_empty() && !token.trim().is_empty() {
            return Ok(BridgeConfig {
                url: url.trim().to_string(),
                token: token.trim().to_string(),
                enabled: true,
                timeout_secs: env_timeout().unwrap_or(DEFAULT_TIMEOUT_SECS),
                instance_id: None,
            });
        }
    }

    if let Some(path) = std::env::var_os("WM_MCP_CONFIG") {
        let path = PathBuf::from(path);
        let value = read_json(&path)?;
        if value.get("instances").is_some() {
            // 明确指定的索引文件是权威来源，不再合并默认实例目录。
            return resolve_index(&value, &dir, false);
        }
        return config_from_value(&value, &dir);
    }

    if let Some(instance_id) = std::env::var("WM_MCP_INSTANCE")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        let path = instance_file_for(&dir, instance_id.trim());
        let value = read_json(&path)?;
        return config_from_value(&value, &dir);
    }

    let index_path = dir.join("mcp.json");
    if index_path.exists() {
        let value = read_json(&index_path)?;
        if value.get("instances").is_some() {
            return resolve_index(&value, &dir, true);
        }
        // 旧版单实例 mcp.json。
        return config_from_value(&value, &dir);
    }

    Err("APP_UNAVAILABLE：找不到 MCP 配置。请先启动 lizl 工作管理应用。".into())
}

fn resolve_index(
    value: &serde_json::Value,
    dir: &Path,
    scan_instance_dir: bool,
) -> Result<BridgeConfig, String> {
    let now = now_unix();
    let mut instances: Vec<serde_json::Value> = value
        .get("instances")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // 索引写入可能存在并发窗口；再扫描实例目录补齐，避免桥静默漏掉另一个实例。
    if scan_instance_dir {
        if let Ok(entries) = std::fs::read_dir(dir.join("mcp-instances")) {
            for entry in entries.flatten() {
                if entry.path().extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(raw) = std::fs::read_to_string(entry.path()) else {
                    continue;
                };
                let Ok(mut inst) = serde_json::from_str::<serde_json::Value>(&raw) else {
                    continue;
                };
                let id = inst
                    .get("instance_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if id.is_empty()
                    || instances
                        .iter()
                        .any(|i| i.get("instance_id").and_then(|v| v.as_str()) == Some(id.as_str()))
                {
                    continue;
                }
                if let Some(obj) = inst.as_object_mut() {
                    obj.insert(
                        "path".into(),
                        serde_json::Value::String(entry.path().to_string_lossy().to_string()),
                    );
                }
                instances.push(inst);
            }
        }
    }

    let mut live: Vec<&serde_json::Value> = instances
        .iter()
        .filter(|inst| {
            inst.get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
                && now.saturating_sub(inst.get("last_seen").and_then(|v| v.as_u64()).unwrap_or(0))
                    <= INSTANCE_STALE_SECS
        })
        .collect();
    live.sort_by_key(|inst| {
        std::cmp::Reverse(inst.get("last_seen").and_then(|v| v.as_u64()).unwrap_or(0))
    });
    match live.len() {
        0 => Err("APP_UNAVAILABLE：没有存活的 lizl 工作管理实例。请先启动应用。".into()),
        1 => {
            let path = live[0]
                .get("path")
                .and_then(|v| v.as_str())
                .map(PathBuf::from);
            if let Some(path) = path.filter(|p| p.exists()) {
                let value = read_json(&path)?;
                config_from_value(&value, dir)
            } else {
                config_from_value(live[0], dir)
            }
        }
        _ => {
            let mut candidates = Vec::new();
            for inst in live {
                let id = inst
                    .get("instance_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                let mode = inst.get("app_mode").and_then(|v| v.as_str()).unwrap_or("?");
                let space = inst
                    .get("data_space_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                candidates.push(format!("{}（{}，空间 {}）", id, mode, space));
            }
            Err(format!(
                "APP_UNAVAILABLE：检测到多个存活的 lizl 工作管理实例，不能静默选择：{}。请设置 WM_MCP_INSTANCE=<instance_id> 或 WM_MCP_CONFIG=<实例文件> 明确选择。",
                candidates.join("；")
            ))
        }
    }
}

pub fn run_stdio_bridge(config: Option<BridgeConfig>) -> std::io::Result<()> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = stdin.lock().read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let has_id = request_has_id(trimmed);
        let response = match &config {
            None => Some(unavailable_response(
                trimmed,
                -32002,
                "APP_UNAVAILABLE：应用未启动或 MCP 配置不可读",
            )),
            Some(cfg) if !cfg.enabled => Some(unavailable_response(
                trimmed,
                -32002,
                "APP_UNAVAILABLE：应用 MCP 已在本地设置中停用",
            )),
            Some(cfg) => {
                match post_json(&cfg.mcp_endpoint(), &cfg.token, trimmed, cfg.timeout_secs) {
                    Ok(body) => {
                        if body.trim().is_empty() {
                            None
                        } else {
                            Some(body)
                        }
                    }
                    Err(err) => {
                        if has_id {
                            Some(unavailable_response(trimmed, err.code, &err.message))
                        } else {
                            // 通知没有响应体；不要把错误当协议消息写到 stdout。
                            eprintln!("[work-manager-mcp] 通知转发失败：{}", err.message);
                            None
                        }
                    }
                }
            }
        };
        if let Some(response) = response {
            stdout.write_all(response.as_bytes())?;
            if !response.ends_with('\n') {
                stdout.write_all(b"\n")?;
            }
            stdout.flush()?;
        }
    }
    Ok(())
}

fn request_has_id(raw: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v.get("id").map(|_| ()))
        .is_some()
}

fn unavailable_response(request: &str, code: i64, message: &str) -> String {
    let id = serde_json::from_str::<serde_json::Value>(request)
        .ok()
        .and_then(|v| v.get("id").cloned())
        .unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
    .to_string()
}

/// 用最简 HTTP/1.1 客户端访问 loopback MCP。只支持 http://。
pub fn post_json(
    endpoint: &str,
    token: &str,
    body: &str,
    timeout_secs: u64,
) -> Result<String, BridgeError> {
    let (host, port, path) = parse_http_url(endpoint)?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| BridgeError::unavailable(format!("无法解析 MCP 地址：{e}")))?
        .next()
        .ok_or_else(|| BridgeError::unavailable("MCP 地址没有可用 IP"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|e| BridgeError::unavailable(format!("无法连接应用 MCP（{e}）")))?;
    let timeout = Duration::from_secs(timeout_secs.clamp(1, 3600));
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        path = path,
        host = host,
        port = port,
        token = token,
        len = body.as_bytes().len(),
        body = body
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| BridgeError::protocol(format!("写入 MCP 失败：{e}")))?;
    stream.flush().ok();

    let mut raw = Vec::new();
    match stream.read_to_end(&mut raw) {
        Ok(_) => {}
        Err(e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
        {
            return Err(BridgeError::timeout(format!(
                "等待服务端超过 {} 秒。服务端可能仍在执行（例如同步或发布）；若刚才是 wm_publish_task，请先调用 wm_list_operations 找到 operation_id，再用 wm_get_operation 查询；也可以查看同步中心。确认结果前不要重复发布。",
                timeout_secs
            )))
        }
        Err(e) => return Err(BridgeError::protocol(format!("读取 MCP 响应失败：{e}"))),
    }
    let text = String::from_utf8_lossy(&raw).to_string();
    let (status, headers, response_body) = parse_http_response(&text)?;

    if status == 401 || status == 403 {
        return Err(BridgeError::unavailable(format!(
            "MCP 鉴权失败（HTTP {status}）"
        )));
    }
    if status == 503 {
        return Err(BridgeError::unavailable("应用 MCP 当前不可用"));
    }
    if status == 400 {
        return Err(BridgeError::protocol(format!(
            "MCP 请求被拒绝（HTTP 400）：{}",
            truncate(&response_body, 300)
        )));
    }
    if !(200..300).contains(&status) {
        return Err(BridgeError::protocol(format!(
            "MCP 返回 HTTP {status}：{}",
            truncate(&response_body, 300)
        )));
    }
    // Streamable HTTP 也允许 text/event-stream；提取 data 行。
    if headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("content-type") && v.contains("text/event-stream"))
    {
        let mut out = String::new();
        for line in response_body.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                out.push_str(data.trim());
            }
        }
        return Ok(out);
    }
    Ok(response_body)
}

fn parse_http_url(url: &str) -> Result<(String, u16, String), BridgeError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| BridgeError::protocol("MCP 地址必须是 http://127.0.0.1:port/mcp"))?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/mcp".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| BridgeError::protocol("MCP 地址端口无效"))?,
        ),
        None => (authority.to_string(), 80),
    };
    Ok((host, port, path))
}

fn parse_http_response(text: &str) -> Result<(u16, Vec<(String, String)>, String), BridgeError> {
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| BridgeError::protocol("MCP 响应头不完整"))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| BridgeError::protocol("MCP 响应状态行无效"))?;
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
    let body = if chunked {
        decode_chunked(body)
    } else {
        body.to_string()
    };
    Ok((status, headers, body))
}

fn decode_chunked(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some(rel) = find_crlf(&bytes[pos..]) else {
            break;
        };
        let line_end = pos + rel;
        let size = std::str::from_utf8(&bytes[pos..line_end])
            .ok()
            .and_then(|s| {
                usize::from_str_radix(s.split(';').next().unwrap_or("0").trim(), 16).ok()
            });
        let Some(size) = size else {
            break;
        };
        pos = line_end + 2;
        if size == 0 || pos + size > bytes.len() {
            break;
        }
        out.extend_from_slice(&bytes[pos..pos + size]);
        pos += size;
        if bytes.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn find_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|w| w == b"\r\n")
}

fn truncate(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    fn write(path: &Path, value: serde_json::Value) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, value.to_string()).unwrap();
    }

    fn clear_env() {
        for key in [
            "WM_MCP_URL",
            "WM_MCP_TOKEN",
            "WM_MCP_CONFIG",
            "WM_MCP_INSTANCE",
            "WM_MCP_CONFIG_DIR",
            "WM_MCP_TIMEOUT_SECS",
        ] {
            std::env::remove_var(key);
        }
    }

    #[test]
    fn loads_bridge_config_from_legacy_file() {
        let _guard = ENV_LOCK.lock().unwrap();
        clear_env();
        let dir = std::env::temp_dir().join(format!("wm-bridge-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mcp.json");
        write(
            &file,
            serde_json::json!({
                "url": "http://127.0.0.1:47831/mcp",
                "token": "file-token",
                "enabled": true
            }),
        );
        std::env::set_var("WM_MCP_CONFIG", &file);
        let cfg = load_config().expect("旧版文件配置应可读取");
        assert_eq!(cfg.url, "http://127.0.0.1:47831/mcp");
        assert_eq!(cfg.token, "file-token");
        assert!(cfg.enabled);
        assert_eq!(cfg.mcp_endpoint(), "http://127.0.0.1:47831/mcp");
        clear_env();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bridge_timeout_reports_server_may_still_run() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((_stream, _addr)) = listener.accept() {
                std::thread::sleep(Duration::from_secs(3));
            }
        });
        let err = post_json(
            &format!("http://127.0.0.1:{port}/mcp"),
            "token",
            r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
            1,
        )
        .expect_err("应超时");
        assert_eq!(err.code, -32004);
        assert!(err.message.contains("可能仍在执行"), "{}", err.message);
        assert!(
            err.message.contains("wm_list_operations"),
            "{}",
            err.message
        );
    }

    #[test]
    fn multiple_live_instances_require_explicit_selection() {
        let _guard = ENV_LOCK.lock().unwrap();
        clear_env();
        let dir = std::env::temp_dir().join(format!("wm-instances-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("mcp-instances")).unwrap();
        std::fs::write(dir.join("mcp-token.txt"), "stable-token").unwrap();

        let now = now_unix();
        let make = |id: &str, port: u16, last_seen: u64| {
            serde_json::json!({
                "instance_id": id,
                "pid": 1234,
                "app_mode": "development",
                "data_space_id": "space-a",
                "url": format!("http://127.0.0.1:{port}/mcp"),
                "enabled": true,
                "started_at": now,
                "last_seen": last_seen,
                "timeout_secs": 120,
                "path": ""
            })
        };
        let i1 = make("dev-1", 47831, now);
        let i2 = make("dev-2", 47832, now);
        let p1 = dir.join("mcp-instances").join("dev-1.json");
        let p2 = dir.join("mcp-instances").join("dev-2.json");
        write(&p1, i1.clone());
        write(&p2, i2.clone());
        let mut e1 = i1.clone();
        e1["path"] = serde_json::Value::String(p1.to_string_lossy().to_string());
        let mut e2 = i2.clone();
        e2["path"] = serde_json::Value::String(p2.to_string_lossy().to_string());
        write(
            &dir.join("mcp.json"),
            serde_json::json!({"version":2,"updated_at":now,"instances":[e1,e2]}),
        );

        std::env::set_var("WM_MCP_CONFIG_DIR", &dir);
        let err = load_config().expect_err("多实例必须拒绝静默选择");
        assert!(err.contains("多个存活"), "{err}");
        assert!(err.contains("WM_MCP_INSTANCE"), "{err}");

        std::env::set_var("WM_MCP_INSTANCE", "dev-1");
        let cfg = load_config().expect("明确选择实例应成功");
        assert_eq!(cfg.url, "http://127.0.0.1:47831/mcp");
        assert_eq!(cfg.token, "stable-token");
        assert_eq!(cfg.instance_id.as_deref(), Some("dev-1"));
        assert_eq!(cfg.timeout_secs, 120);

        std::env::set_var("WM_MCP_TIMEOUT_SECS", "7");
        let cfg = load_config().unwrap();
        assert_eq!(cfg.timeout_secs, 7, "环境变量可覆盖桥超时");

        // 只剩 stale 实例时，默认索引不应选择它。
        std::env::remove_var("WM_MCP_INSTANCE");
        std::env::remove_var("WM_MCP_TIMEOUT_SECS");
        let _ = std::fs::remove_file(&p1);
        let _ = std::fs::remove_file(&p2);
        let stale = make("dev-3", 47833, now.saturating_sub(10_000));
        let p3 = dir.join("mcp-instances").join("dev-3.json");
        write(&p3, stale.clone());
        let mut e3 = stale;
        e3["path"] = serde_json::Value::String(p3.to_string_lossy().to_string());
        write(
            &dir.join("mcp.json"),
            serde_json::json!({"version":2,"updated_at":now,"instances":[e3]}),
        );
        let err = load_config().expect_err("stale 实例不应被选中");
        assert!(err.contains("没有存活"), "{err}");

        clear_env();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
