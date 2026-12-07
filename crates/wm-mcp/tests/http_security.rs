//! HTTP 传输安全复测：Bearer token、Host 与 Origin 校验。
//! 只使用临时库与 fake 适配器。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use todo_core::integrations::fake::FakeAdapter;
use todo_core::{McpRuntimeConfig, WorkManagerService, ZenTaoAdapter};
use wm_mcp::McpHandler;

fn setup() -> (Arc<WorkManagerService>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("wm-http-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("tasks.db");
    let adapter = Arc::new(FakeAdapter::new(vec![])) as Arc<dyn ZenTaoAdapter>;
    let service = Arc::new(WorkManagerService::open(&db, adapter).unwrap());
    service.set_mcp_config(McpRuntimeConfig {
        enabled: true,
        allow_write: false,
        url: None,
        token_configured: true,
    });
    (service, db)
}

fn request(port: u16, host: &str, auth: Option<&str>, origin: Option<&str>) -> String {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":{}}"#;
    let mut req = format!(
        "POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(auth) = auth {
        req.push_str(&format!("Authorization: Bearer {auth}\r\n"));
    }
    if let Some(origin) = origin {
        req.push_str(&format!("Origin: {origin}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);

    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream.write_all(req.as_bytes()).unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn http_transport_requires_token_and_loopback_origin() {
    let (service, db) = setup();
    let handler = Arc::new(McpHandler::new(service));
    let enabled = Arc::new(AtomicBool::new(true));
    let shutdown = Arc::new(AtomicBool::new(false));
    let (port, server) =
        wm_mcp::http::start(handler, "secret-token".into(), enabled, shutdown.clone(), 0).unwrap();
    let host = format!("127.0.0.1:{port}");

    let no_auth = request(port, &host, None, None);
    assert!(
        no_auth.starts_with("HTTP/1.1 401"),
        "缺少 token 应 401: {no_auth}"
    );

    let bad_origin = request(
        port,
        &host,
        Some("secret-token"),
        Some("http://evil.example"),
    );
    assert!(
        bad_origin.starts_with("HTTP/1.1 403"),
        "异常 Origin 应 403: {bad_origin}"
    );

    let bad_host = request(port, "evil.example:80", Some("secret-token"), None);
    assert!(bad_host.starts_with("HTTP/1.1 403"), "异常 Host 应 403");

    let ok = request(
        port,
        &host,
        Some("secret-token"),
        Some(&format!("http://127.0.0.1:{port}")),
    );
    assert!(ok.starts_with("HTTP/1.1 200"), "合法请求应 200: {ok}");
    assert!(ok.contains("\"jsonrpc\":\"2.0\""));

    shutdown.store(true, Ordering::SeqCst);
    let _ = server.join();
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}
