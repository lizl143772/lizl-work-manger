//! MCP 协议握手、工具暴露与只读拒写复测。

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use todo_core::integrations::fake::FakeAdapter;
use todo_core::{McpRuntimeConfig, WorkManagerService, ZenTaoAdapter};
use wm_mcp::McpHandler;

fn setup() -> (Arc<WorkManagerService>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("wm-mcp-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tasks.db");
    let adapter = Arc::new(FakeAdapter::new(vec![])) as Arc<dyn ZenTaoAdapter>;
    let service = Arc::new(WorkManagerService::open(&path, adapter).unwrap());
    service.set_mcp_config(McpRuntimeConfig {
        enabled: true,
        allow_write: false,
        url: None,
        token_configured: true,
    });
    (service, path)
}

fn rpc(handler: &McpHandler, id: u64, method: &str, params: Value) -> Value {
    let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    let response = handler
        .handle_message(&request.to_string())
        .expect("请求应有响应");
    serde_json::from_str(&response).unwrap()
}

fn tool_names(handler: &McpHandler) -> Vec<String> {
    let v = rpc(handler, 2, "tools/list", json!({}));
    v["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn initialize_and_tools_list_follow_mcp_shape() {
    let (service, db) = setup();
    let handler = McpHandler::new(service.clone());

    let init = rpc(
        &handler,
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name":"test-client","version":"1.0"}
        }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "lizl-work-manager");

    // notifications/initialized 是通知，不应有响应。
    let notif = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    assert!(handler.handle_message(&notif.to_string()).is_none());

    let names = tool_names(&handler);
    for required in [
        "wm_app_info",
        "wm_list_projects",
        "wm_list_tasks",
        "wm_get_task",
        "wm_list_subtasks",
        "wm_get_zentao_context",
        "wm_prepare_publish",
        "wm_get_operation",
    ] {
        assert!(names.contains(&required.to_string()), "缺少 {required}");
    }
    // 默认只读：写工具不暴露。
    assert!(!names.contains(&"wm_create_task".to_string()));

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn read_only_mcp_rejects_write_and_serves_reads() {
    let (service, db) = setup();
    let handler = McpHandler::new(service.clone());

    let denied = rpc(
        &handler,
        3,
        "tools/call",
        json!({"name":"wm_create_task","arguments":{"title":"不应创建"}}),
    );
    assert_eq!(denied["error"]["code"], -32003);
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap()
            .contains("只读"),
        "应说明只读模式拒绝写入"
    );
    assert_eq!(
        service.list_tasks(Default::default()).unwrap().total,
        0,
        "拒绝写入后不应产生任务"
    );

    let app_info = rpc(
        &handler,
        4,
        "tools/call",
        json!({"name":"wm_app_info","arguments":{}}),
    );
    assert_eq!(app_info["result"]["isError"], false);
    assert!(
        app_info["result"]["structuredContent"]["data_space_id"]
            .as_str()
            .unwrap()
            .len()
            > 0
    );

    let list = rpc(
        &handler,
        5,
        "tools/call",
        json!({"name":"wm_list_tasks","arguments":{"limit":10}}),
    );
    assert_eq!(list["result"]["isError"], false);
    assert_eq!(list["result"]["structuredContent"]["total"], 0);

    // 未知工具走 JSON-RPC 错误，而不是工具业务 isError。
    let unknown = rpc(
        &handler,
        6,
        "tools/call",
        json!({"name":"wm_drop_database","arguments":{}}),
    );
    assert_eq!(unknown["error"]["code"], -32602);

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn granting_write_exposes_write_tools_and_allows_create() {
    let (service, db) = setup();
    service.set_mcp_config(McpRuntimeConfig {
        enabled: true,
        allow_write: true,
        url: None,
        token_configured: true,
    });
    let handler = McpHandler::new(service.clone());

    let names = tool_names(&handler);
    assert!(names.contains(&"wm_create_task".to_string()));
    assert!(names.contains(&"wm_publish_task".to_string()));
    assert!(names.contains(&"wm_sync_now".to_string()));

    let created = rpc(
        &handler,
        7,
        "tools/call",
        json!({"name":"wm_create_task","arguments":{
            "title":"MCP 创建的任务",
            "priority":2,
            "idempotency_key":"mcp-key-1"
        }}),
    );
    assert_eq!(created["result"]["isError"], false);
    let task_id = created["result"]["structuredContent"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 同 key 重放返回同一任务。
    let replay = rpc(
        &handler,
        8,
        "tools/call",
        json!({"name":"wm_create_task","arguments":{
            "title":"MCP 创建的任务",
            "priority":2,
            "idempotency_key":"mcp-key-1"
        }}),
    );
    assert_eq!(replay["result"]["structuredContent"]["task"]["id"], task_id);

    // 更新按 revision 校验。
    let revision = created["result"]["structuredContent"]["revision"]
        .as_i64()
        .unwrap();
    let updated = rpc(
        &handler,
        9,
        "tools/call",
        json!({"name":"wm_update_task","arguments":{
            "task_id": task_id,
            "expected_revision": revision,
            "title":"改名后的任务",
            "personal_note":"个人备注"
        }}),
    );
    assert_eq!(updated["result"]["isError"], false);
    assert_eq!(
        updated["result"]["structuredContent"]["task"]["title"],
        "改名后的任务"
    );

    let stale = rpc(
        &handler,
        10,
        "tools/call",
        json!({"name":"wm_update_task","arguments":{
            "task_id": task_id,
            "expected_revision": revision,
            "title":"过期 revision"
        }}),
    );
    assert_eq!(stale["result"]["isError"], true);
    assert_eq!(
        stale["result"]["structuredContent"]["error"]["code"],
        "STALE_REVISION"
    );

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn data_space_id_mismatch_is_rejected() {
    let (service, db) = setup();
    let handler = McpHandler::new(service.clone());
    let v = rpc(
        &handler,
        11,
        "tools/call",
        json!({"name":"wm_list_tasks","arguments":{"data_space_id":"另一个空间"}}),
    );
    assert_eq!(v["result"]["isError"], true);
    assert_eq!(
        v["result"]["structuredContent"]["error"]["code"],
        "DATA_SPACE_CHANGED"
    );
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}
