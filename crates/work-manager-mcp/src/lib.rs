//! stdio → loopback HTTP 桥。
//!
//! 本进程**不打开 SQLite**，只把 stdin 的 JSON-RPC 消息转发给正在运行的
//! Tauri 应用内的 loopback MCP 服务；应用未启动时返回清晰的 APP_UNAVAILABLE。
//! stdout 只输出协议消息，日志一律写 stderr。

use std::io::{BufRead, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub url: String,
    pub token: String,
    pub enabled: bool,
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

/// 默认配置文件位置：Tauri app_config_dir 下的 mcp.json。
pub fn config_file_path() -> PathBuf {
    if let Some(path) = std::env::var_os("WM_MCP_CONFIG") {
        return PathBuf::from(path);
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata)
            .join("com.lizl.workmanager")
            .join("mcp.json");
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(xdg)
            .join("com.lizl.workmanager")
            .join("mcp.json");
    }
    PathBuf::from("mcp.json")
}

/// 读取桥接配置：环境变量优先（测试/高级用户），否则读应用写出的 mcp.json。
pub fn load_config() -> Result<BridgeConfig, String> {
    let env_url = std::env::var("WM_MCP_URL").ok();
    let env_token = std::env::var("WM_MCP_TOKEN").ok();
    if let (Some(url), Some(token)) = (env_url.clone(), env_token.clone()) {
        return Ok(BridgeConfig {
            url,
            token,
            enabled: true,
        });
    }

    let path = config_file_path();
    let content = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "APP_UNAVAILABLE：无法读取 MCP 配置 {}（{}）。请先启动 lizl 工作管理应用。",
            path.display(),
            e
        )
    })?;
    let value: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("MCP 配置格式无效：{e}"))?;
    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or(env_url)
        .unwrap_or_else(|| "http://127.0.0.1:47831".into());
    let token = value
        .get("token")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or(env_token)
        .ok_or_else(|| "MCP 配置缺少 token".to_string())?;
    let enabled = value
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    Ok(BridgeConfig {
        url,
        token,
        enabled,
    })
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
            None => Some(unavailable_response(trimmed, "应用未启动或 MCP 配置不可读")),
            Some(cfg) if !cfg.enabled => {
                Some(unavailable_response(trimmed, "应用 MCP 已在本地设置中停用"))
            }
            Some(cfg) => match post_json(&cfg.mcp_endpoint(), &cfg.token, trimmed) {
                Ok(body) => {
                    if body.trim().is_empty() {
                        None
                    } else {
                        Some(body)
                    }
                }
                Err(err) => {
                    if has_id {
                        Some(unavailable_response(trimmed, &err))
                    } else {
                        // 通知没有响应体；不要把错误当协议消息写到 stdout。
                        eprintln!("[work-manager-mcp] 通知转发失败：{err}");
                        None
                    }
                }
            },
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

fn unavailable_response(request: &str, message: &str) -> String {
    let id = serde_json::from_str::<serde_json::Value>(request)
        .ok()
        .and_then(|v| v.get("id").cloned())
        .unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32002,
            "message": format!("APP_UNAVAILABLE：{message}")
        }
    })
    .to_string()
}

/// 用最简 HTTP/1.1 客户端访问 loopback MCP。只支持 http://。
pub fn post_json(endpoint: &str, token: &str, body: &str) -> Result<String, String> {
    let (host, port, path) = parse_http_url(endpoint)?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("无法解析 MCP 地址：{e}"))?
        .next()
        .ok_or_else(|| "MCP 地址没有可用 IP".to_string())?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3))
        .map_err(|e| format!("APP_UNAVAILABLE：无法连接应用 MCP（{e}）"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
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
        .map_err(|e| format!("写入 MCP 失败：{e}"))?;
    stream.flush().ok();

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("读取 MCP 响应失败：{e}"))?;
    let text = String::from_utf8_lossy(&raw).to_string();
    let (status, headers, response_body) = parse_http_response(&text)?;

    if status == 401 || status == 403 {
        return Err(format!("APP_UNAVAILABLE：MCP 鉴权失败（HTTP {status}）"));
    }
    if status == 503 {
        return Err("APP_UNAVAILABLE：应用 MCP 当前不可用".to_string());
    }
    if !(200..300).contains(&status) {
        return Err(format!(
            "MCP 返回 HTTP {status}：{}",
            truncate(&response_body, 300)
        ));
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

fn parse_http_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| "MCP 地址必须是 http://127.0.0.1:port/mcp".to_string())?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/mcp".to_string()),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| "MCP 地址端口无效".to_string())?,
        ),
        None => (authority.to_string(), 80),
    };
    Ok((host, port, path))
}

fn parse_http_response(text: &str) -> Result<(u16, Vec<(String, String)>, String), String> {
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "MCP 响应头不完整".to_string())?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| "MCP 响应状态行无效".to_string())?;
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
        let Some(size) = size else { break };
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

    #[test]
    fn loads_bridge_config_from_file() {
        let dir = std::env::temp_dir().join(format!("wm-bridge-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("mcp.json");
        std::fs::write(
            &file,
            serde_json::json!({
                "url": "http://127.0.0.1:47831/mcp",
                "token": "file-token",
                "enabled": true
            })
            .to_string(),
        )
        .unwrap();

        // 测试进程内没有其他用例依赖这些变量；显式清理 URL/TOKEN，验证走文件分支。
        std::env::set_var("WM_MCP_CONFIG", &file);
        std::env::remove_var("WM_MCP_URL");
        std::env::remove_var("WM_MCP_TOKEN");
        let cfg = load_config().expect("文件配置应可读取");
        assert_eq!(cfg.url, "http://127.0.0.1:47831/mcp");
        assert_eq!(cfg.token, "file-token");
        assert!(cfg.enabled);
        assert_eq!(cfg.mcp_endpoint(), "http://127.0.0.1:47831/mcp");

        std::env::remove_var("WM_MCP_CONFIG");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
