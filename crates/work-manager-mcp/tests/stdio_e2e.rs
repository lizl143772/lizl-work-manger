//! 端到端协议复测：真实 HTTP 服务 + 真实 stdio 桥二进制 + 临时库 + fake 适配器。

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use todo_core::integrations::fake::FakeAdapter;
use todo_core::{McpRuntimeConfig, WorkManagerService, ZenTaoAdapter};
use wm_mcp::McpHandler;

#[test]
fn stdio_bridge_talks_to_loopback_http_mcp() {
    let dir = std::env::temp_dir().join(format!("wm-bridge-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("tasks.db");

    let adapter = Arc::new(FakeAdapter::new(vec![])) as Arc<dyn ZenTaoAdapter>;
    let service = Arc::new(WorkManagerService::open(&db, adapter).unwrap());
    service.set_mcp_config(McpRuntimeConfig {
        enabled: true,
        permissions: todo_core::McpPermissions::none(),
        url: None,
        token_configured: true,
        instance_id: None,
    });

    let handler = Arc::new(McpHandler::new(service.clone()));
    let enabled = Arc::new(AtomicBool::new(true));
    let shutdown = Arc::new(AtomicBool::new(false));
    let (port, server) = wm_mcp::http::start(
        handler,
        "test-token-e2e".into(),
        enabled,
        shutdown.clone(),
        0,
    )
    .unwrap();

    let exe = env!("CARGO_BIN_EXE_work-manager-mcp");
    let mut child = Command::new(exe)
        .env("WM_MCP_URL", format!("http://127.0.0.1:{}/mcp", port))
        .env("WM_MCP_TOKEN", "test-token-e2e")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());

    {
        let mut stdout = stdout;
        let mut call = |request: Value| -> Value {
            let line = serde_json::to_string(&request).unwrap();
            writeln!(stdin, "{line}").unwrap();
            stdin.flush().unwrap();
            let mut response = String::new();
            stdout.read_line(&mut response).unwrap();
            serde_json::from_str(&response).unwrap()
        };

        let init = call(json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-11-25","capabilities":{},
                      "clientInfo":{"name":"e2e","version":"1"}}
        }));
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(init["result"]["serverInfo"]["name"], "lizl-work-manager");

        let tools = call(json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}));
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"wm_app_info"));
        assert!(!names.contains(&"wm_create_task"), "默认只读");

        let info = call(json!({
            "jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"wm_app_info","arguments":{}}
        }));
        assert_eq!(info["result"]["isError"], false);
        assert!(
            info["result"]["structuredContent"]["data_space_id"]
                .as_str()
                .unwrap()
                .len()
                > 0
        );

        let denied = call(json!({
            "jsonrpc":"2.0","id":4,"method":"tools/call",
            "params":{"name":"wm_create_task","arguments":{"title":"不应创建"}}
        }));
        assert_eq!(denied["result"]["isError"], true);
        assert_eq!(
            denied["result"]["structuredContent"]["error"]["code"],
            "FORBIDDEN"
        );
    }

    drop(stdin);
    let _ = child.wait();

    shutdown.store(true, Ordering::SeqCst);
    let _ = server.join();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bridge_reports_app_unavailable_when_server_is_down() {
    let exe = env!("CARGO_BIN_EXE_work-manager-mcp");
    let mut child = Command::new(exe)
        .env("WM_MCP_URL", "http://127.0.0.1:9/mcp")
        .env("WM_MCP_TOKEN", "nobody")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc":"2.0","id":9,"method":"tools/list","params":{}})
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut response = String::new();
    stdout.read_line(&mut response).unwrap();
    let v: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(v["id"], 9);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("APP_UNAVAILABLE"),
        "应明确返回应用不可用"
    );
    drop(stdin);
    let _ = child.wait();
}
