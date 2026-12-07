//! MCP 协议握手、分项权限、空间绑定、只读拒写与正文分段复测。

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use todo_core::integrations::fake::FakeAdapter;
use todo_core::{McpPermissions, McpRuntimeConfig, WorkManagerService, ZenTaoAdapter};
use wm_mcp::McpHandler;

fn setup(permissions: McpPermissions) -> (Arc<WorkManagerService>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("wm-mcp-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tasks.db");
    let adapter = Arc::new(FakeAdapter::new(vec![])) as Arc<dyn ZenTaoAdapter>;
    let service = Arc::new(WorkManagerService::open(&path, adapter).unwrap());
    service.set_mcp_config(McpRuntimeConfig {
        enabled: true,
        permissions,
        url: None,
        token_configured: true,
        instance_id: None,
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

fn identity(handler: &McpHandler) -> (String, u64) {
    let v = rpc(
        handler,
        99,
        "tools/call",
        json!({"name":"wm_app_info","arguments":{}}),
    );
    let sc = &v["result"]["structuredContent"];
    (
        sc["data_space_id"].as_str().unwrap().to_string(),
        sc["generation"].as_u64().unwrap(),
    )
}

fn call(handler: &McpHandler, id: u64, name: &str, arguments: Value) -> Value {
    rpc(
        handler,
        id,
        "tools/call",
        json!({"name": name, "arguments": arguments}),
    )
}

#[test]
fn initialize_and_tools_list_follow_mcp_shape() {
    let (service, db) = setup(McpPermissions::none());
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
    for write in [
        "wm_create_task",
        "wm_update_task",
        "wm_sync_now",
        "wm_publish_task",
        "wm_bind_remote_task",
        "wm_resolve_unknown_operation",
    ] {
        assert!(
            !names.contains(&write.to_string()),
            "只读时不应暴露 {write}"
        );
    }

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn read_only_mcp_rejects_write_with_tool_error() {
    let (service, db) = setup(McpPermissions::none());
    let handler = McpHandler::new(service.clone());

    let denied = call(&handler, 3, "wm_create_task", json!({"title":"不应创建"}));
    assert_eq!(denied["result"]["isError"], true);
    assert_eq!(
        denied["result"]["structuredContent"]["error"]["code"],
        "FORBIDDEN"
    );
    assert_eq!(
        service.list_tasks(Default::default()).unwrap().total,
        0,
        "拒绝写入后不应产生任务"
    );

    let app_info = call(&handler, 4, "wm_app_info", json!({}));
    assert_eq!(app_info["result"]["isError"], false);
    assert!(
        app_info["result"]["structuredContent"]["data_space_id"]
            .as_str()
            .unwrap()
            .len()
            > 0
    );

    let list = call(&handler, 5, "wm_list_tasks", json!({"limit":10}));
    assert_eq!(list["result"]["isError"], false);
    assert_eq!(list["result"]["structuredContent"]["total"], 0);
    assert!(list["result"]["structuredContent"]["data_space_id"].is_string());
    assert!(list["result"]["structuredContent"]["generation"].is_u64());

    let unknown = call(&handler, 6, "wm_drop_database", json!({}));
    assert_eq!(unknown["error"]["code"], -32602);

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn write_permissions_are_split_by_purpose() {
    let (service, db) = setup(McpPermissions {
        tasks_write_local: true,
        ..Default::default()
    });
    let handler = McpHandler::new(service.clone());
    let names = tool_names(&handler);
    assert!(names.contains(&"wm_create_task".to_string()));
    assert!(names.contains(&"wm_update_task".to_string()));
    assert!(!names.contains(&"wm_sync_now".to_string()));
    assert!(!names.contains(&"wm_publish_task".to_string()));
    assert!(!names.contains(&"wm_resolve_unknown_operation".to_string()));

    let (space, generation) = identity(&handler);
    let denied_sync = call(
        &handler,
        7,
        "wm_sync_now",
        json!({"data_space_id":space,"expected_generation":generation}),
    );
    assert_eq!(denied_sync["result"]["isError"], true);
    assert_eq!(
        denied_sync["result"]["structuredContent"]["error"]["code"],
        "FORBIDDEN"
    );

    service.set_mcp_config(McpRuntimeConfig {
        enabled: true,
        permissions: McpPermissions {
            tasks_write_local: true,
            sync_run: true,
            zentao_publish: true,
            resolve_unknown: true,
        },
        url: None,
        token_configured: true,
        instance_id: None,
    });
    let names = tool_names(&handler);
    for tool in [
        "wm_create_task",
        "wm_update_task",
        "wm_sync_now",
        "wm_publish_task",
        "wm_bind_remote_task",
        "wm_resolve_unknown_operation",
    ] {
        assert!(names.contains(&tool.to_string()), "应暴露 {tool}");
    }

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn write_requires_space_binding_and_rejects_stale_generation() {
    let (service, db) = setup(McpPermissions {
        tasks_write_local: true,
        ..Default::default()
    });
    let handler = McpHandler::new(service.clone());

    let missing = call(&handler, 10, "wm_create_task", json!({"title":"缺少绑定"}));
    assert_eq!(missing["result"]["isError"], true);
    assert_eq!(
        missing["result"]["structuredContent"]["error"]["code"],
        "DATA_SPACE_BINDING_REQUIRED"
    );

    let (space, generation) = identity(&handler);
    let wrong_gen = call(
        &handler,
        11,
        "wm_create_task",
        json!({"title":"错误 generation","data_space_id":space,"expected_generation":generation + 99}),
    );
    assert_eq!(
        wrong_gen["result"]["structuredContent"]["error"]["code"],
        "DATA_SPACE_CHANGED"
    );

    let created = call(
        &handler,
        12,
        "wm_create_task",
        json!({
            "title":"MCP 创建的任务",
            "priority":2,
            "idempotency_key":"mcp-key-1",
            "data_space_id":space,
            "expected_generation":generation
        }),
    );
    assert_eq!(created["result"]["isError"], false);
    let task_id = created["result"]["structuredContent"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let revision = created["result"]["structuredContent"]["revision"]
        .as_i64()
        .unwrap();

    let replay = call(
        &handler,
        13,
        "wm_create_task",
        json!({
            "title":"MCP 创建的任务",
            "priority":2,
            "idempotency_key":"mcp-key-1",
            "data_space_id":space,
            "expected_generation":generation
        }),
    );
    assert_eq!(replay["result"]["structuredContent"]["task"]["id"], task_id);

    let updated = call(
        &handler,
        14,
        "wm_update_task",
        json!({
            "task_id":task_id,
            "expected_revision":revision,
            "title":"改名后的任务",
            "personal_note":"个人备注",
            "data_space_id":space,
            "expected_generation":generation
        }),
    );
    assert_eq!(updated["result"]["isError"], false);
    let new_revision = updated["result"]["structuredContent"]["revision"]
        .as_i64()
        .unwrap();

    let stale = call(
        &handler,
        15,
        "wm_update_task",
        json!({
            "task_id":task_id,
            "expected_revision":revision,
            "title":"过期 revision",
            "data_space_id":space,
            "expected_generation":generation
        }),
    );
    assert_eq!(stale["result"]["isError"], true);
    assert_eq!(
        stale["result"]["structuredContent"]["error"]["code"],
        "STALE_REVISION"
    );
    assert!(new_revision > revision);

    // 读请求可省略绑定；若提供错误的 space_id 也要拒绝。
    let wrong_space = call(
        &handler,
        16,
        "wm_list_tasks",
        json!({"data_space_id":"另一个空间"}),
    );
    assert_eq!(wrong_space["result"]["isError"], true);
    assert_eq!(
        wrong_space["result"]["structuredContent"]["error"]["code"],
        "DATA_SPACE_CHANGED"
    );

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn get_task_description_is_segmented() {
    let (service, db) = setup(McpPermissions {
        tasks_write_local: true,
        ..Default::default()
    });
    let handler = McpHandler::new(service.clone());
    let (space, generation) = identity(&handler);

    let long = "0123456789".repeat(10);
    let created = call(
        &handler,
        20,
        "wm_create_task",
        json!({
            "title":"长正文",
            "description":long,
            "data_space_id":space,
            "expected_generation":generation
        }),
    );
    let task_id = created["result"]["structuredContent"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let first = call(
        &handler,
        21,
        "wm_get_task",
        json!({"task_id":task_id,"include_description":true,"max_description_chars":25}),
    );
    let meta = &first["result"]["structuredContent"]["description_meta"];
    assert_eq!(meta["description_total_chars"], 100);
    assert_eq!(meta["description_returned_chars"], 25);
    assert_eq!(meta["description_has_more"], true);
    assert_eq!(meta["next_description_offset"], 25);

    let second = call(
        &handler,
        22,
        "wm_get_task",
        json!({"task_id":task_id,"include_description":true,"max_description_chars":25,"description_offset":25}),
    );
    let meta2 = &second["result"]["structuredContent"]["description_meta"];
    assert_eq!(meta2["description_offset"], 25);

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn all_write_tools_require_space_binding() {
    let (service, db) = setup(McpPermissions {
        tasks_write_local: true,
        sync_run: true,
        zentao_publish: true,
        resolve_unknown: true,
    });
    let handler = McpHandler::new(service.clone());
    for (id, name, args) in [
        (30, "wm_create_task", serde_json::json!({"title":"x"})),
        (31, "wm_update_task", serde_json::json!({"task_id":"t"})),
        (32, "wm_sync_now", serde_json::json!({})),
        (
            33,
            "wm_publish_task",
            serde_json::json!({"preview_id":"p","preview_hash":"h","idempotency_key":"k"}),
        ),
        (
            34,
            "wm_bind_remote_task",
            serde_json::json!({"task_id":"t","site_id":"s","remote_id":"1"}),
        ),
        (
            35,
            "wm_resolve_unknown_operation",
            serde_json::json!({"operation_id":"o","confirmed_not_created":true,"reason":"r"}),
        ),
    ] {
        let v = call(&handler, id, name, args);
        assert_eq!(v["result"]["isError"], true, "{name} 缺绑定应拒绝");
        assert_eq!(
            v["result"]["structuredContent"]["error"]["code"], "DATA_SPACE_BINDING_REQUIRED",
            "{name}"
        );
    }
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}
