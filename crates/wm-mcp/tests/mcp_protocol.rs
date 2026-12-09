//! MCP 协议握手、分项权限、空间绑定、只读拒写与正文分段复测。

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use todo_core::integrations::fake::{FakeAdapter, FakePage};
use todo_core::models::integration::{IntegrationSiteInput, RemoteTaskData, SyncInput};
use todo_core::models::task::{CreateTaskInput, TaskUpdateInput};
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

// ---------- 统一内容模型 / 附件契约 ----------

const PNG_DATA_URL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/lZq9KAAAAABJRU5ErkJggg==";

fn setup_with_pages(
    permissions: McpPermissions,
    pages: Vec<FakePage>,
) -> (Arc<WorkManagerService>, PathBuf) {
    let (service, path, _adapter) = setup_with_pages_and_adapter(permissions, pages);
    (service, path)
}

fn setup_with_pages_and_adapter(
    permissions: McpPermissions,
    pages: Vec<FakePage>,
) -> (Arc<WorkManagerService>, PathBuf, Arc<FakeAdapter>) {
    let dir = std::env::temp_dir().join(format!("wm-mcp-content-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tasks.db");
    let adapter = Arc::new(FakeAdapter::new(pages));
    let service = Arc::new(
        WorkManagerService::open(&path, adapter.clone() as Arc<dyn ZenTaoAdapter>).unwrap(),
    );
    service.set_remote_file_cache_root(dir.join("remote-file-cache"));
    service.set_mcp_config(McpRuntimeConfig {
        enabled: true,
        permissions,
        url: None,
        token_configured: true,
        instance_id: None,
    });
    (service, path, adapter)
}

fn configure_site_and_sync(service: &WorkManagerService) -> String {
    let site = service
        .create_site(IntegrationSiteInput {
            timezone: None,
            name: "内容站点".into(),
            base_url: "http://192.168.8.253:18888".into(),
            profile_ref: Some("default".into()),
            account: Some("alice".into()),
            display_name: None,
            execution_ids: vec![1],
            history_days: Some(90),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .unwrap();
    service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site.id.clone()),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();
    site.id
}

fn imported_task_with_image() -> RemoteTaskData {
    let desc = r#"<p>部署页说明</p><p><img onload="setImageSize(this,0)" src="/index.php?m=file&f=read&t=png&fileID=91" alt="index.php?m=file&f=read&t=png&fileID=91" /></p><p>1.根据需求实现</p>"#;
    RemoteTaskData {
        id: "700".into(),
        title: "含图任务".into(),
        description: Some(desc.into()),
        status: "wait".into(),
        assigned_to: Some("alice".into()),
        opened_by: Some("alice".into()),
        execution_id: Some(1),
        raw: serde_json::json!({"id":"700","status":"wait","desc":desc}),
        ..Default::default()
    }
}

#[test]
fn get_task_returns_clean_markdown_content_and_attachment_metadata() {
    let (service, db) = setup_with_pages(
        McpPermissions::none(),
        vec![FakePage::new(vec![imported_task_with_image()])],
    );
    configure_site_and_sync(&service);
    let handler = McpHandler::new(service.clone());
    let tasks = service.list_tasks(Default::default()).unwrap();
    let task_id = tasks.items[0].id.clone();

    let got = call(&handler, 40, "wm_get_task", json!({"task_id": task_id}));
    let sc = &got["result"]["structuredContent"];
    let description = sc["task"]["description"].as_str().unwrap_or_default();
    assert!(
        description.contains("zentao-file://"),
        "默认应返回干净 Markdown 占位: {description}"
    );
    assert!(!description.contains("<p>"), "不得返回原始 HTML");
    assert!(
        !description.to_ascii_lowercase().contains("onload"),
        "不得泄漏事件属性"
    );
    assert!(!description.contains("{91.png}"), "不得泄漏未展开占位");
    assert!(description.contains("\n\n1.根据"), "图片与后文不得粘连");

    assert_eq!(sc["content"]["format"], "markdown");
    assert_eq!(sc["content"]["source_format"], "html");
    assert_eq!(sc["content"]["derived_from_html"], true);
    assert_eq!(sc["content"]["raw_available"], true);
    assert_eq!(sc["content"]["local_edited"], false);

    let attachments = sc["attachments"].as_array().unwrap();
    let zentao = attachments
        .iter()
        .find(|a| a["source"] == "zentao")
        .expect("应有禅道图片元数据");
    assert_eq!(zentao["file_id"], "91");
    assert_eq!(zentao["read_state"], "downloadable");
    assert_eq!(zentao["can_fetch"], true);
    assert!(zentao["uri"].as_str().unwrap().starts_with("wm://tasks/"));
    assert!(zentao["remote_url"].as_str().unwrap().contains("fileID=91"));
    assert!(
        !got.to_string().contains("data:image"),
        "默认详情不得内联任何 base64"
    );

    // include_raw 才返回保真 HTML，且仍按字符分页。
    let raw = call(
        &handler,
        41,
        "wm_get_task",
        json!({"task_id": task_id, "include_raw": true, "max_description_chars": 10}),
    );
    let raw_sc = &raw["result"]["structuredContent"];
    assert!(raw_sc["raw"]["available"].as_bool().unwrap());
    assert!(
        raw_sc["raw"]["text"]
            .as_str()
            .unwrap()
            .starts_with("<p>部署页"),
        "raw 应按字符分页返回保真 HTML 开头"
    );
    assert_eq!(raw_sc["raw"]["meta"]["raw_has_more"], true);
    assert!(raw_sc["raw"]["meta"]["raw_total_chars"].as_u64().unwrap() > 10);
    assert_eq!(raw_sc["description_meta"]["description_has_more"], true);

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn get_attachment_returns_zentao_auth_required_and_local_image() {
    let (service, db) = setup_with_pages(
        McpPermissions::none(),
        vec![FakePage::new(vec![imported_task_with_image()])],
    );
    configure_site_and_sync(&service);
    let handler = McpHandler::new(service.clone());
    let tasks = service.list_tasks(Default::default()).unwrap();
    let task_id = tasks.items[0].id.clone();

    // 禅道图片：未配置登录/下载时返回结构化 AUTH_REQUIRED，不伪造图片。
    let zentao = call(
        &handler,
        50,
        "wm_get_attachment",
        json!({"task_id": task_id, "attachment_id": "att-zentao-91"}),
    );
    let zsc = &zentao["result"]["structuredContent"];
    assert_eq!(zentao["result"]["isError"], true);
    assert_eq!(zsc["error"]["code"], "AUTH_REQUIRED");
    assert_eq!(zsc["read_state"], "auth_required");
    assert_eq!(zsc["attachment"]["file_id"], "91");
    assert!(zsc["remote_url"].as_str().unwrap().contains("fileID=91"));
    assert!(
        zentao["result"]["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["type"] != "image"),
        "未取得登录态时不得伪造 image block"
    );

    // 本地粘贴图片：在字节上限内返回 MCP image content。
    let local = service
        .create_task(
            CreateTaskInput {
                title: "带本地图".into(),
                project_id: None,
                description: Some("正文".into()),
                priority: None,
                parent_id: None,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    service
        .update_task(
            &local.id,
            TaskUpdateInput {
                attachments: Some(Some(serde_json::json!([PNG_DATA_URL]).to_string())),
                ..Default::default()
            },
        )
        .unwrap();
    let meta = call(&handler, 51, "wm_get_task", json!({"task_id": local.id}));
    let local_att = meta["result"]["structuredContent"]["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["source"] == "local")
        .expect("本地附件元数据");
    assert_eq!(local_att["read_state"], "inline_base64");
    let local_id = local_att["id"].as_str().unwrap().to_string();

    let image = call(
        &handler,
        52,
        "wm_get_attachment",
        json!({"task_id": local.id, "attachment_id": local_id}),
    );
    let blocks = image["result"]["content"].as_array().unwrap();
    let image_block = blocks
        .iter()
        .find(|b| b["type"] == "image")
        .expect("本地图片应返回 image content");
    assert_eq!(image_block["mimeType"], "image/png");
    assert_eq!(
        image_block["data"].as_str().unwrap(),
        PNG_DATA_URL.split_once(";base64,").unwrap().1
    );

    // 超限：结构化错误，绝不截断后假装成功。
    let too_large = call(
        &handler,
        53,
        "wm_get_attachment",
        json!({"task_id": local.id, "attachment_id": local_id, "max_bytes": 1}),
    );
    assert_eq!(too_large["result"]["isError"], true);
    assert_eq!(
        too_large["result"]["structuredContent"]["error"]["code"],
        "ATTACHMENT_TOO_LARGE"
    );

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn get_attachment_returns_zentao_image_content_and_resource_blob() {
    use todo_core::integrations::fake::FakeFileResponse;
    use todo_core::{RemoteFileMetadata, RemoteFilePrincipal};

    let (service, db, adapter) = setup_with_pages_and_adapter(
        McpPermissions::none(),
        vec![FakePage::new(vec![imported_task_with_image()])],
    );
    configure_site_and_sync(&service);
    // 受控通道返回一张真实 PNG 魔数的位图，并声明它属于远端任务 700。
    let png: Vec<u8> = {
        let mut v = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
        v.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        v
    };
    adapter.set_file_metadata(
        "91",
        RemoteFileMetadata {
            file_id: "91".into(),
            filename: Some("截图.png".into()),
            extension: Some("png".into()),
            object_type: Some("task".into()),
            object_id: Some("700".into()),
        },
        RemoteFilePrincipal {
            account: "alice".into(),
            server: "http://192.168.8.253:18888".into(),
            key: "alice@http://192.168.8.253:18888".into(),
        },
    );
    adapter.set_file_response(
        "91",
        FakeFileResponse::Bytes {
            content_type: Some("application/octet-stream".into()),
            body: png.clone(),
        },
    );
    let handler = McpHandler::new(service.clone());
    let tasks = service.list_tasks(Default::default()).unwrap();
    let task_id = tasks.items[0].id.clone();

    let first = call(
        &handler,
        60,
        "wm_get_attachment",
        json!({"task_id": task_id, "attachment_id": "att-zentao-91"}),
    );
    let blocks = first["result"]["content"].as_array().unwrap();
    let image = blocks
        .iter()
        .find(|b| b["type"] == "image")
        .expect("站内图片应返回 MCP image content");
    assert_eq!(image["mimeType"], "image/png");
    assert_eq!(first["result"]["structuredContent"]["from_cache"], false);
    assert_eq!(
        first["result"]["structuredContent"]["read_state"],
        "downloaded"
    );

    // 第二次仍需回源元数据校验；元数据通过后命中缓存，不再下载。
    adapter.set_file_response(
        "91",
        FakeFileResponse::Error(todo_core::AdapterError::non_retryable(
            "REMOTE_UNAVAILABLE",
            "缓存命中不应再次访问下载端点",
        )),
    );
    let second = call(
        &handler,
        61,
        "wm_get_attachment",
        json!({"task_id": task_id, "attachment_id": "att-zentao-91"}),
    );
    assert_eq!(second["result"]["isError"], false);
    assert_eq!(second["result"]["structuredContent"]["from_cache"], true);
    assert_eq!(
        second["result"]["structuredContent"]["read_state"],
        "cached"
    );

    // resources/read 走同一实现，返回 blob。
    let uri = "wm://tasks/".to_string() + &task_id + "/attachments/att-zentao-91";
    let read = rpc(&handler, 62, "resources/read", json!({"uri": uri}));
    let blob = read["result"]["contents"][0]["blob"]
        .as_str()
        .expect("resources/read 应返回 blob");
    assert!(!blob.is_empty());
    assert_eq!(read["result"]["contents"][0]["mimeType"], "image/png");

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn get_attachment_cache_is_not_served_after_remote_permission_revoked() {
    use todo_core::integrations::fake::FakeFileResponse;
    use todo_core::{RemoteFileMetadata, RemoteFilePrincipal};

    let (service, db, adapter) = setup_with_pages_and_adapter(
        McpPermissions::none(),
        vec![FakePage::new(vec![imported_task_with_image()])],
    );
    configure_site_and_sync(&service);
    let png: Vec<u8> = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
    adapter.set_file_metadata(
        "91",
        RemoteFileMetadata {
            file_id: "91".into(),
            filename: None,
            extension: Some("png".into()),
            object_type: Some("task".into()),
            object_id: Some("700".into()),
        },
        RemoteFilePrincipal {
            account: "alice".into(),
            server: "http://192.168.8.253:18888".into(),
            key: "alice@http://192.168.8.253:18888".into(),
        },
    );
    adapter.set_file_response(
        "91",
        FakeFileResponse::Bytes {
            content_type: Some("application/octet-stream".into()),
            body: png,
        },
    );
    let handler = McpHandler::new(service.clone());
    let tasks = service.list_tasks(Default::default()).unwrap();
    let task_id = tasks.items[0].id.clone();
    call(
        &handler,
        70,
        "wm_get_attachment",
        json!({"task_id": task_id, "attachment_id": "att-zentao-91"}),
    );

    // 远端撤权：缓存不得继续返回；工具与 resources/read 都不给 image/blob。
    adapter.set_file_metadata_error(
        "91",
        todo_core::AdapterError::non_retryable("AUTH_REQUIRED", "已撤权"),
    );
    let revoked = call(
        &handler,
        71,
        "wm_get_attachment",
        json!({"task_id": task_id, "attachment_id": "att-zentao-91"}),
    );
    assert_eq!(revoked["result"]["isError"], true);
    assert_eq!(
        revoked["result"]["structuredContent"]["error"]["code"],
        "AUTH_REQUIRED"
    );
    assert!(
        revoked["result"]["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["type"] != "image"),
        "撤权后不得返回 image block"
    );
    let uri = "wm://tasks/".to_string() + &task_id + "/attachments/att-zentao-91";
    let read = rpc(&handler, 72, "resources/read", json!({"uri": uri}));
    assert!(
        read.get("error").is_some(),
        "撤权后 resources/read 必须失败"
    );
    assert!(service
        .with_db(|db| db.get_remote_file_cache(
            &tasks.items[0].remote.as_ref().expect("远端链接").site_id,
            "91"
        ))
        .unwrap()
        .is_none());

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn write_tools_enforce_description_format_contract() {
    let (service, db) = setup(McpPermissions {
        tasks_write_local: true,
        ..Default::default()
    });
    let handler = McpHandler::new(service.clone());
    let (space, generation) = identity(&handler);
    let base = json!({"data_space_id": space, "expected_generation": generation});

    // 拒绝 html。
    let mut args = base.clone();
    args["title"] = json!("x");
    args["description"] = json!("<p>x</p>");
    args["description_format"] = json!("html");
    let html = call(&handler, 60, "wm_create_task", args);
    assert_eq!(html["result"]["isError"], true);
    assert_eq!(
        html["result"]["structuredContent"]["error"]["code"],
        "VALIDATION_ERROR"
    );

    // description 与别名同时传 → 冲突。
    let mut args = base.clone();
    args["title"] = json!("别名冲突");
    args["description"] = json!("a");
    args["description_markdown"] = json!("b");
    let conflict = call(&handler, 61, "wm_create_task", args);
    assert_eq!(conflict["result"]["isError"], true);

    // plain 显式落库。
    let mut args = base.clone();
    args["title"] = json!("纯文本");
    args["description"] = json!("纯文本正文");
    args["description_format"] = json!("plain");
    let created = call(&handler, 62, "wm_create_task", args);
    assert_eq!(created["result"]["isError"], false);
    let task_id = created["result"]["structuredContent"]["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let got = call(&handler, 63, "wm_get_task", json!({"task_id": task_id}));
    assert_eq!(
        got["result"]["structuredContent"]["task"]["content_format"],
        "plain"
    );

    // 别名 description_markdown 可用。
    let mut args = base.clone();
    args["title"] = json!("别名");
    args["description_markdown"] = json!("## 标题");
    let alias = call(&handler, 64, "wm_create_task", args);
    assert_eq!(alias["result"]["isError"], false);

    // 更新拒绝 html。
    let mut args = base.clone();
    args["task_id"] = json!(task_id);
    args["description"] = json!("<p>x</p>");
    args["description_format"] = json!("html");
    let updated = call(&handler, 65, "wm_update_task", args);
    assert_eq!(updated["result"]["isError"], true);
    assert_eq!(
        updated["result"]["structuredContent"]["error"]["code"],
        "VALIDATION_ERROR"
    );

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn list_tasks_never_returns_body_or_attachment_base64() {
    let (service, db) = setup(McpPermissions {
        tasks_write_local: true,
        ..Default::default()
    });
    let handler = McpHandler::new(service.clone());
    let task = service
        .create_task(
            CreateTaskInput {
                title: "列表不夹带正文".into(),
                project_id: None,
                description: Some("不应出现在列表里的正文".into()),
                priority: None,
                parent_id: None,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    service
        .update_task(
            &task.id,
            TaskUpdateInput {
                attachments: Some(Some(serde_json::json!([PNG_DATA_URL]).to_string())),
                ..Default::default()
            },
        )
        .unwrap();
    let listed = call(&handler, 70, "wm_list_tasks", json!({}));
    let text = listed["result"].to_string();
    assert!(!text.contains("不应出现在列表里的正文"), "列表不得返回正文");
    assert!(!text.contains("data:image"), "列表不得返回附件 base64");
    assert!(
        !text.contains("description_markdown"),
        "列表不得返回派生正文"
    );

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

#[test]
fn direct_mode_allows_local_agent_writes_but_keeps_remote_permissions_closed() {
    let (service, db) = setup(McpPermissions::default());
    let handler = McpHandler::new_direct(service.clone());

    let listed = rpc(&handler, 1, "tools/list", json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"wm_create_task"));
    assert!(names.contains(&"wm_claim_task"));
    assert!(names.contains(&"wm_update_progress"));
    assert!(names.contains(&"wm_request_owner"));
    assert!(!names.contains(&"wm_sync_now"));
    assert!(!names.contains(&"wm_publish_task"));

    let created = call(&handler, 2, "wm_create_task", json!({"title":"direct task","agent":"bot-a"}));
    assert_ne!(created["result"]["isError"], true);
    let task_id = created["result"]["structuredContent"]["task"]["id"].as_str().unwrap().to_string();

    let claimed = call(&handler, 3, "wm_claim_task", json!({"task_id": task_id, "agent":"bot-a"}));
    assert_ne!(claimed["result"]["isError"], true);

    for (id, name, args) in [
        (10, "wm_sync_now", json!({})),
        (11, "wm_publish_task", json!({"preview_id":"p","preview_hash":"h","idempotency_key":"k"})),
        (12, "wm_resolve_unknown_operation", json!({"operation_id":"o","expected_revision":1,"confirmed_not_created":true,"reason":"r"})),
    ] {
        let res = call(&handler, id, name, args);
        assert_eq!(res["result"]["isError"], true, "{name} 在 direct 模式下仍应受权限拒绝");
        assert_eq!(res["result"]["structuredContent"]["error"]["code"], "FORBIDDEN");
    }

    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}
