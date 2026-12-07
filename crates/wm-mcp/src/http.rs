//! 最小 loopback HTTP 传输：只支持 POST /mcp（Streamable HTTP 的 JSON 响应模式）。
//! 不开放 0.0.0.0；即使 localhost 也检查 Bearer token、Host 与 Origin。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crate::McpHandler;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(20);

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// 启动 loopback MCP 服务。优先使用 `preferred_port`，被占用时回落到临时端口。
/// 返回实际端口与线程句柄；`shutdown` 置 true 后 accept 循环退出。
pub fn start(
    handler: Arc<McpHandler>,
    token: String,
    enabled: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    preferred_port: u16,
) -> std::io::Result<(u16, JoinHandle<()>)> {
    let (listener, port) = bind_loopback(preferred_port)?;
    let handle =
        std::thread::spawn(move || serve(listener, port, handler, token, enabled, shutdown));
    Ok((port, handle))
}

fn bind_loopback(preferred_port: u16) -> std::io::Result<(TcpListener, u16)> {
    match TcpListener::bind(("127.0.0.1", preferred_port)) {
        Ok(l) => {
            let port = l.local_addr()?.port();
            Ok((l, port))
        }
        Err(_) if preferred_port != 0 => {
            let l = TcpListener::bind(("127.0.0.1", 0))?;
            let port = l.local_addr()?.port();
            Ok((l, port))
        }
        Err(e) => Err(e),
    }
}

fn serve(
    listener: TcpListener,
    port: u16,
    handler: Arc<McpHandler>,
    token: String,
    enabled: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) {
    let _ = listener.set_nonblocking(true);
    let session_id = uuid::Uuid::new_v4().to_string();
    eprintln!("[wm-mcp] loopback MCP 监听 127.0.0.1:{port}（POST /mcp）");
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let handler = handler.clone();
                let token = token.clone();
                let enabled = enabled.clone();
                let session_id = session_id.clone();
                std::thread::spawn(move || {
                    if let Err(e) =
                        handle_connection(stream, port, handler, token, enabled, session_id)
                    {
                        eprintln!("[wm-mcp] 连接处理失败：{e}");
                    }
                });
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("[wm-mcp] accept 失败：{e}");
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    eprintln!("[wm-mcp] loopback MCP 已停止");
}

fn handle_connection(
    mut stream: TcpStream,
    port: u16,
    handler: Arc<McpHandler>,
    token: String,
    enabled: Arc<AtomicBool>,
    session_id: String,
) -> std::io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(READ_TIMEOUT));

    let Some(request) = read_request(&mut stream)? else {
        return Ok(());
    };

    // Host 校验：只接受 loopback（防 DNS rebinding）。
    let host = request
        .headers
        .get("host")
        .map(|s| s.as_str())
        .unwrap_or_default();
    if !is_loopback_host(host, port) {
        return write_json_error(
            &mut stream,
            403,
            "Forbidden",
            -32003,
            "拒绝非本机 Host",
            None,
        );
    }

    // Origin 校验：浏览器来源必须是本机；原生客户端通常不带 Origin。
    if let Some(origin) = request.headers.get("origin") {
        if !is_loopback_origin(origin) {
            return write_json_error(
                &mut stream,
                403,
                "Forbidden",
                -32003,
                "拒绝异常 Origin",
                None,
            );
        }
    }

    // 即使 localhost 也鉴权。
    let auth_ok = request
        .headers
        .get("authorization")
        .map(|v| bearer_matches(v, &token))
        .unwrap_or(false);
    if !auth_ok {
        return write_json_error(
            &mut stream,
            401,
            "Unauthorized",
            -32001,
            "缺少或错误的 Bearer token",
            None,
        );
    }

    if !enabled.load(Ordering::SeqCst) {
        return write_json_error(
            &mut stream,
            503,
            "Service Unavailable",
            -32002,
            "APP_UNAVAILABLE：应用 MCP 已在本地设置中停用",
            None,
        );
    }

    // 规范要求：客户端在初始化后发送 MCP-Protocol-Version；无效版本返回 400。
    // 缺省时按向后兼容接受，init 阶段仍会协商。
    if let Some(version) = request.headers.get("mcp-protocol-version") {
        if !crate::SUPPORTED_PROTOCOL_VERSIONS.contains(&version.trim()) {
            return write_json_error(
                &mut stream,
                400,
                "Bad Request",
                -32600,
                "不支持的 MCP-Protocol-Version",
                None,
            );
        }
    }

    if request.path != "/mcp" && request.path != "/" {
        return write_json_error(
            &mut stream,
            404,
            "Not Found",
            -32004,
            "未知的 MCP 路径",
            None,
        );
    }

    if request.method != "POST" {
        // 不提供 SSE GET；明确返回 405，而不是假装支持。
        return write_json_error(
            &mut stream,
            405,
            "Method Not Allowed",
            -32005,
            "此 MCP 传输只支持 POST /mcp（JSON 响应）",
            Some(("Allow", "POST")),
        );
    }

    let body = match String::from_utf8(request.body) {
        Ok(s) => s,
        Err(_) => {
            return write_json_error(
                &mut stream,
                400,
                "Bad Request",
                -32700,
                "请求体不是 UTF-8 JSON",
                None,
            )
        }
    };

    match handler.handle_message(&body) {
        Some(response) => write_json_ok(&mut stream, &response, &session_id),
        // 通知：202 Accepted，无响应体。
        None => write_status(&mut stream, 202, "Accepted", &[], b""),
    }
}

fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<Request>> {
    let mut buf: Vec<u8> = Vec::new();
    let header_end = loop {
        if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "header too large",
            ));
        }
        if !read_more(stream, &mut buf)? {
            return Ok(None);
        }
    };

    let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    if method.is_empty() || path.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bad request line",
        ));
    }

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    let chunked = headers
        .get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);

    if chunked {
        while !body.windows(5).any(|w| w == b"0\r\n\r\n") {
            if body.len() > MAX_BODY_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "body too large",
                ));
            }
            if !read_more(stream, &mut body)? {
                break;
            }
        }
        body = decode_chunked(&body)?;
    } else {
        while body.len() < content_length {
            if body.len() > MAX_BODY_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "body too large",
                ));
            }
            if !read_more(stream, &mut body)? {
                break;
            }
        }
        body.truncate(content_length.min(body.len()));
    }

    Ok(Some(Request {
        method,
        path,
        headers,
        body,
    }))
}

fn read_more(stream: &mut TcpStream, buf: &mut Vec<u8>) -> std::io::Result<bool> {
    let mut tmp = [0u8; 8192];
    match stream.read(&mut tmp) {
        Ok(0) => Ok(false),
        Ok(n) => {
            buf.extend_from_slice(&tmp[..n]);
            Ok(true)
        }
        Err(ref e)
            if e.kind() == std::io::ErrorKind::WouldBlock
                || e.kind() == std::io::ErrorKind::TimedOut =>
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "read timeout",
            ))
        }
        Err(e) => Err(e),
    }
}

fn decode_chunked(raw: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let line_end = find_subsequence(&raw[pos..], b"\r\n")
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "chunk size"))?
            + pos;
        let size_str = std::str::from_utf8(&raw[pos..line_end]).unwrap_or("0");
        let size = usize::from_str_radix(size_str.split(';').next().unwrap_or("0").trim(), 16)
            .map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid chunk size")
            })?;
        pos = line_end + 2;
        if size == 0 {
            break;
        }
        if pos + size > raw.len() {
            break;
        }
        out.extend_from_slice(&raw[pos..pos + size]);
        pos += size;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    Ok(out)
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn is_loopback_host(host: &str, port: u16) -> bool {
    let host = host.trim();
    let without_port = host
        .strip_prefix("127.0.0.1:")
        .map(|_| "127.0.0.1")
        .or_else(|| host.strip_prefix("localhost:").map(|_| "localhost"))
        .or_else(|| host.strip_prefix("[::1]:").map(|_| "[::1]"));
    let base = without_port.unwrap_or(host);
    // 端口必须匹配实际监听端口（允许客户端写 localhost 或 127.0.0.1）。
    let port_ok = host
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .map(|p| p == port)
        .unwrap_or(false);
    matches!(base, "127.0.0.1" | "localhost" | "[::1]") && port_ok
}

fn is_loopback_origin(origin: &str) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    o.starts_with("http://127.0.0.1:")
        || o.starts_with("http://localhost:")
        || o.starts_with("http://[::1]:")
        || o == "http://127.0.0.1"
        || o == "http://localhost"
        || o == "tauri://localhost"
        || o == "https://tauri.localhost"
}

fn bearer_matches(header: &str, token: &str) -> bool {
    let Some(value) = header
        .trim()
        .strip_prefix("Bearer ")
        .or_else(|| header.trim().strip_prefix("bearer "))
    else {
        return false;
    };
    constant_time_eq(value.trim().as_bytes(), token.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn write_json_ok(stream: &mut TcpStream, body: &str, session_id: &str) -> std::io::Result<()> {
    write_status(
        stream,
        200,
        "OK",
        &[
            ("Content-Type", "application/json; charset=utf-8"),
            ("Mcp-Session-Id", session_id),
            ("Cache-Control", "no-store"),
        ],
        body.as_bytes(),
    )
}

fn write_json_error(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    code: i64,
    message: &str,
    extra: Option<(&str, &str)>,
) -> std::io::Result<()> {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": null,
        "error": {"code": code, "message": message}
    })
    .to_string();
    let mut headers = vec![
        ("Content-Type", "application/json; charset=utf-8"),
        ("Cache-Control", "no-store"),
    ];
    if let Some((k, v)) = extra {
        headers.push((k, v));
    }
    write_status(stream, status, reason, &headers, body.as_bytes())
}

fn write_status(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<()> {
    let mut response = format!(
        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        status,
        reason,
        body.len()
    );
    for (k, v) in headers {
        response.push_str(k);
        response.push_str(": ");
        response.push_str(v);
        response.push_str("\r\n");
    }
    response.push_str("\r\n");
    stream.write_all(response.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
