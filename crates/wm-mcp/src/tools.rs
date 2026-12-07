//! MCP 工具定义与调度。所有写操作都调用同一 `WorkManagerService`；
//! 不暴露密码、任意 SQL、shell 或任意路径工具。

use std::sync::Arc;

use serde_json::{json, Value};

use todo_core::models::integration::{
    BindRemoteTaskInput, PreparePublishInput, PublishFields, PublishInput, SyncInput,
};
use todo_core::models::task::{CreateTaskInput, TaskQuery, TaskStatus, TaskUpdateInput};
use todo_core::{ServiceError, WorkManagerService};

use crate::McpHandler;

/// JSON-RPC 级错误（未知工具、非法参数），区别于工具业务失败。
#[derive(Clone, Debug)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: msg.into(),
        }
    }
    pub fn unknown_tool(name: &str) -> Self {
        Self {
            code: -32602,
            message: format!("未知工具：{name}"),
        }
    }
}

pub fn tool_definitions(permissions: &todo_core::McpPermissions) -> Value {
    let mut tools = vec![
        read_tool(
            "wm_app_info",
            "应用信息",
            "返回数据空间 ID、generation、同步最后成功时间、MCP 权限与能力；不含凭据或完整私人路径。",
            json!({"type":"object","properties":{"data_space_id":{"type":"string"}}}),
        ),
        read_tool(
            "wm_list_projects",
            "列出项目",
            "分页列出本地项目（个人分类，不等同禅道项目/执行）。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "include_archived":{"type":"boolean"},
                "cursor":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":200}
            }}),
        ),
        read_tool(
            "wm_list_tasks",
            "列出任务",
            "分页列出本地任务摘要（默认不含正文与附件）。可按项目、状态、关键字、时间、站点与远端状态筛选。每条任务的 remote 字段是结构化来源（provider/origin/remote_id/web_url/availability/last_synced_at），判断禅道来源请读 remote.origin（imported=同步导入/published=本地发布/bound=手动绑定/unknown=历史关联）与 remote.provider，不要从标题或正文猜测。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "project_id":{"type":"string"},
                "statuses":{"type":"array","items":{"type":"string","enum":["todo","in_progress","completed"]}},
                "keyword":{"type":"string"},
                "created_from":{"type":"string"},
                "created_to":{"type":"string"},
                "completed_from":{"type":"string"},
                "completed_to":{"type":"string"},
                "site_id":{"type":"string"},
                "remote_state":{"type":"string"},
                "include_deleted":{"type":"boolean"},
                "cursor":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":200}
            }}),
        ),
        read_tool(
            "wm_get_task",
            "读取任务",
            "读取单个任务；include_description=false 时不返回正文。返回 revision 与结构化来源 remote（provider/origin/remote_id/web_url/availability/last_synced_at）：origin 表示关联建立方式（imported=禅道同步导入/published=本地发布/bound=手动绑定/unknown=历史关联不可证），来源标签与界面显示一致；不要依据标题/正文推断来源。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "task_id":{"type":"string"},
                "include_description":{"type":"boolean"},
                "max_description_chars":{"type":"integer","minimum":1,"maximum":50000},
                "description_offset":{"type":"integer","minimum":0}
            },"required":["task_id"]}),
        ),
        read_tool(
            "wm_list_subtasks",
            "列出子任务",
            "分页列出某主任务或全部子任务。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "parent_id":{"type":"string"},
                "cursor":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":200}
            }}),
        ),
        read_tool(
            "wm_get_zentao_context",
            "读取发布上下文",
            "读取指定站点/执行的任务类型、成员、需求、模块与必填字段。字段来自 CLI 契约与站点，不把 props 当可写 schema。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "site_id":{"type":"string"},
                "execution_id":{"type":"integer"}
            },"required":["site_id","execution_id"]}),
        ),
        read_tool(
            "wm_prepare_publish",
            "准备发布预览",
            "生成短期发布预览（preview_id/hash、缺失字段、警告、规范化 payload）。不外发、不创建远端任务。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "task_id":{"type":"string"},
                "site_id":{"type":"string"},
                "execution_id":{"type":"integer"},
                "expected_revision":{"type":"integer"},
                "fields":{"type":"object","properties":{
                    "type":{"type":"string"},
                    "assigned_to":{"type":"string"},
                    "story_id":{"type":"integer"},
                    "module_id":{"type":"integer"},
                    "priority":{"type":"integer","minimum":1,"maximum":4},
                    "estimate_hours":{"type":"number","minimum":0},
                    "est_started":{"type":"string"},
                    "deadline":{"type":"string"},
                    "description":{"type":"string"}
                }}
            },"required":["task_id","site_id","execution_id"]}),
        ),
        read_tool(
            "wm_get_operation",
            "读取操作",
            "查询发布/绑定操作的当前状态、远端编号、错误与下一步建议。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "operation_id":{"type":"string"}
            },"required":["operation_id"]}),
        ),
    ];

    if permissions.tasks_write_local {
        tools.push(write_tool(
            "wm_create_task",
            "创建本地任务",
            "创建本地草稿（离线可用）。必须携带 data_space_id + expected_generation。idempotency_key 相同的重复调用返回同一任务；不同内容返回 IDEMPOTENCY_CONFLICT。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "title":{"type":"string"},
                "project_id":{"type":"string"},
                "description":{"type":"string"},
                "priority":{"type":"integer","minimum":0,"maximum":3},
                "parent_id":{"type":"string"},
                "idempotency_key":{"type":"string"}
            },"required":["data_space_id","expected_generation","title"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_update_task",
            "更新本地任务",
            "必须携带 data_space_id + expected_generation。按 expected_revision 做乐观并发更新；null 表示清空，缺省表示不修改。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "expected_revision":{"type":"integer"},
                "title":{"type":["string","null"]},
                "description":{"type":["string","null"]},
                "due_date":{"type":["string","null"]},
                "completed_at":{"type":["string","null"]},
                "started_at":{"type":["string","null"]},
                "time_spent":{"type":["integer","null"]},
                "personal_note":{"type":["string","null"]},
                "idempotency_key":{"type":"string"}
            },"required":["data_space_id","expected_generation","task_id"]}),
            false,
        ));
    }

    if permissions.sync_run {
        tools.push(write_tool(
            "wm_sync_now",
            "立即同步",
            "按站点/范围执行完整分页扫描。必须携带 data_space_id + expected_generation。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "site_id":{"type":"string"},
                "scope_id":{"type":"string"},
                "mode":{"type":"string","enum":["full"]}
            },"required":["data_space_id","expected_generation"]}),
            false,
        ));
    }

    if permissions.zentao_publish {
        tools.push(write_tool(
            "wm_publish_task",
            "发布任务到禅道",
            "确认发布预览并持久化 outbox，创建后 GET 核验并回填编号/链接。必须携带 data_space_id + expected_generation。结果未知时返回 REMOTE_RESULT_UNKNOWN；确认未创建后先调用 wm_resolve_unknown_operation 解除，再重新预览发布。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "preview_id":{"type":"string"},
                "preview_hash":{"type":"string"},
                "idempotency_key":{"type":"string"}
            },"required":["data_space_id","expected_generation","preview_id","preview_hash","idempotency_key"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_bind_remote_task",
            "绑定已有远端任务",
            "先 GET 核验远端任务存在，再绑定到本地任务；可同时把 unknown 的原发布操作接回。必须携带 data_space_id + expected_generation。不会创建远端任务。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "site_id":{"type":"string"},
                "remote_id":{"type":"string"},
                "expected_revision":{"type":"integer"},
                "operation_id":{"type":"string"}
            },"required":["data_space_id","expected_generation","task_id","site_id","remote_id"]}),
            false,
        ));
    }

    if permissions.resolve_unknown {
        tools.push(write_tool(
            "wm_resolve_unknown_operation",
            "解除未知发布操作",
            "仅在人工核查并确认远端**未创建**后使用。将 unknown 操作标记为 resolved（保留原操作与审计），之后可重新预览发布。必须携带 data_space_id + expected_generation、confirmed_not_created=true 和非空原因；不会自动把“查不到”当作不存在。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "operation_id":{"type":"string"},
                "expected_revision":{"type":"integer"},
                "confirmed_not_created":{"type":"boolean"},
                "reason":{"type":"string"},
                "actor":{"type":"string"}
            },"required":["data_space_id","expected_generation","operation_id","expected_revision","confirmed_not_created","reason"]}),
            false,
        ));
    }

    Value::Array(tools)
}

fn read_tool(name: &str, title: &str, description: &str, input_schema: Value) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": input_schema,
        "outputSchema": {"type": "object"},
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    })
}

fn write_tool(
    name: &str,
    title: &str,
    description: &str,
    input_schema: Value,
    destructive: bool,
) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": input_schema,
        "outputSchema": {"type": "object"},
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": destructive,
            "idempotentHint": false,
            "openWorldHint": true
        }
    })
}

pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
}

pub fn call_tool(handler: &McpHandler, call: ToolCall) -> Result<Value, RpcError> {
    let service = handler.service();
    let args = call.arguments.clone();
    let permissions = service.mcp_config().permissions;
    let data_space_id = get_str(&args, "data_space_id");
    let expected_generation = get_u64(&args, "expected_generation");

    // 读请求可省略绑定；若提供则必须与当前空间/generation 一致。
    if let Err(err) =
        service.validate_optional_binding(data_space_id.as_deref(), expected_generation)
    {
        return Ok(tool_error(service, err));
    }

    let (is_write, allowed, permission_name) = match call.name.as_str() {
        "wm_create_task" | "wm_update_task" => (
            true,
            permissions.tasks_write_local,
            "tasks:write_local（本地任务写）",
        ),
        "wm_sync_now" => (true, permissions.sync_run, "sync:run（同步执行）"),
        "wm_publish_task" | "wm_bind_remote_task" => (
            true,
            permissions.zentao_publish,
            "zentao:publish（禅道发布/绑定）",
        ),
        "wm_resolve_unknown_operation" => (
            true,
            permissions.resolve_unknown,
            "zentao:resolve_unknown（解除未知发布操作）",
        ),
        _ => (false, true, ""),
    };
    if is_write && !allowed {
        return Ok(tool_error(
            service,
            ServiceError::forbidden(format!(
                "MCP 未授予「{}」权限；请在应用设置的「AI 接入 / MCP」中按用途单独开启",
                permission_name
            )),
        ));
    }
    // 所有写工具都必须携带 data_space_id + expected_generation；缺省拒绝。
    if is_write {
        if let Err(err) =
            service.require_write_binding(data_space_id.as_deref(), expected_generation)
        {
            return Ok(tool_error(service, err));
        }
    }

    let result = match call.name.as_str() {
        "wm_app_info" => service.app_info_for_mcp().map(|v| {
            tool_ok(
                serde_json::to_value(&v).unwrap_or(Value::Null),
                &format!(
                    "数据空间 {}（generation {}），同步最后成功：{}；MCP 权限：{}。",
                    v.data_space_id,
                    v.generation,
                    v.sync.last_success_at.as_deref().unwrap_or("尚未同步"),
                    describe_permissions(&v.permissions)
                ),
            )
        }),
        "wm_list_projects" => list_projects(handler, &args),
        "wm_list_tasks" => list_tasks(handler, &args),
        "wm_get_task" => get_task(handler, &args),
        "wm_list_subtasks" => list_subtasks(handler, &args),
        "wm_get_zentao_context" => get_context(handler, &args),
        "wm_prepare_publish" => prepare_publish(handler, &args),
        "wm_get_operation" => get_operation(handler, &args),
        "wm_create_task" => create_task(
            handler,
            &args,
            data_space_id.as_deref(),
            expected_generation,
        ),
        "wm_update_task" => update_task(
            handler,
            &args,
            data_space_id.as_deref(),
            expected_generation,
        ),
        "wm_publish_task" => publish_task(
            handler,
            &args,
            data_space_id.as_deref(),
            expected_generation,
        ),
        "wm_bind_remote_task" => bind_remote_task(
            handler,
            &args,
            data_space_id.as_deref(),
            expected_generation,
        ),
        "wm_sync_now" => sync_now(
            handler,
            &args,
            data_space_id.as_deref(),
            expected_generation,
        ),
        "wm_resolve_unknown_operation" => resolve_unknown(
            handler,
            &args,
            data_space_id.as_deref(),
            expected_generation,
        ),
        other => return Err(RpcError::unknown_tool(other)),
    };
    match result {
        Ok(mut value) => {
            attach_identity(&mut value, service);
            Ok(value)
        }
        Err(err) => Ok(tool_error(service, err)),
    }
}

fn describe_permissions(p: &todo_core::McpPermissions) -> String {
    let mut parts = Vec::new();
    if p.tasks_write_local {
        parts.push("本地任务写");
    }
    if p.sync_run {
        parts.push("同步执行");
    }
    if p.zentao_publish {
        parts.push("禅道发布/绑定");
    }
    if p.resolve_unknown {
        parts.push("解除未知操作");
    }
    if parts.is_empty() {
        "只读".into()
    } else {
        parts.join("、")
    }
}

fn attach_identity(value: &mut Value, service: &Arc<WorkManagerService>) {
    let (space_id, generation) = service.space_identity();
    if let Some(obj) = value
        .get_mut("structuredContent")
        .and_then(|v| v.as_object_mut())
    {
        obj.entry("data_space_id")
            .or_insert_with(|| Value::String(space_id));
        obj.entry("generation")
            .or_insert_with(|| Value::from(generation));
    }
}

// ---------- 读工具 ----------

fn list_projects(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let include_archived = get_bool(args, "include_archived").unwrap_or(false);
    let limit = get_u32(args, "limit").unwrap_or(50).clamp(1, 200);
    let filter = json!({"tool":"wm_list_projects","include_archived":include_archived});
    let filter_hash = todo_core::services::filter_hash(&filter);
    let page = match get_str(args, "cursor") {
        Some(cursor) => service.read_cursor(&cursor, &filter_hash)?,
        None => 1,
    };
    let all = service.list_projects(include_archived)?;
    let total = all.len() as u64;
    let start = ((page - 1) * limit) as usize;
    let items: Vec<_> = all.into_iter().skip(start).take(limit as usize).collect();
    let has_more = (start as u64 + items.len() as u64) < total;
    let next_cursor = if has_more {
        Some(service.make_cursor(&filter_hash, page + 1, 900))
    } else {
        None
    };
    Ok(tool_ok(
        json!({"items": items, "total": total, "page": page, "page_size": limit, "has_more": has_more, "next_cursor": next_cursor}),
        &format!("返回 {} 个项目（共 {} 个）。", items.len(), total),
    ))
}

fn list_tasks(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let limit = get_u32(args, "limit").unwrap_or(50).clamp(1, 200);
    let statuses = match args.get("statuses") {
        Some(Value::Array(arr)) => {
            let mut out = Vec::new();
            for v in arr {
                if let Some(s) = v.as_str() {
                    out.push(
                        s.parse::<TaskStatus>()
                            .map_err(|_| ServiceError::validation(format!("非法状态：{s}")))?,
                    );
                }
            }
            Some(out)
        }
        _ => None,
    };
    let filter = json!({
        "tool":"wm_list_tasks",
        "project_id": args.get("project_id"),
        "statuses": args.get("statuses"),
        "keyword": args.get("keyword"),
        "created_from": args.get("created_from"),
        "created_to": args.get("created_to"),
        "completed_from": args.get("completed_from"),
        "completed_to": args.get("completed_to"),
        "site_id": args.get("site_id"),
        "remote_state": args.get("remote_state"),
        "include_deleted": args.get("include_deleted"),
    });
    let filter_hash = todo_core::services::filter_hash(&filter);
    let page = match get_str(args, "cursor") {
        Some(cursor) => service.read_cursor(&cursor, &filter_hash)?,
        None => 1,
    };
    let query = TaskQuery {
        project_id: get_str(args, "project_id"),
        statuses,
        created_from: get_str(args, "created_from"),
        created_to: get_str(args, "created_to"),
        completed_from: get_str(args, "completed_from"),
        completed_to: get_str(args, "completed_to"),
        keyword: get_str(args, "keyword"),
        sort_by: None,
        sort_desc: None,
        page: Some(page),
        page_size: Some(limit),
        include_deleted: get_bool(args, "include_deleted"),
        site_id: get_str(args, "site_id"),
        remote_state: get_str(args, "remote_state"),
    };
    let result = service.list_tasks(query)?;
    // MCP 列表默认不返回正文与附件。
    let mut items = result.items;
    for task in items.iter_mut() {
        task.description = None;
        task.attachments = None;
    }
    let has_more = (page as u64 * limit as u64) < result.total;
    let next_cursor = if has_more {
        Some(service.make_cursor(&filter_hash, page + 1, 900))
    } else {
        None
    };
    let sync = service.sync_status();
    Ok(tool_ok(
        json!({
            "items": items,
            "total": result.total,
            "page": page,
            "page_size": limit,
            "has_more": has_more,
            "next_cursor": next_cursor,
            "data_space_id": service.snapshot().space_id,
            "last_synced_at": sync.last_success_at,
        }),
        &format!(
            "返回 {} 条任务（共 {} 条，第 {} 页）。数据为本地缓存，最后成功同步：{}。",
            items.len(),
            result.total,
            page,
            sync.last_success_at.as_deref().unwrap_or("尚未同步")
        ),
    ))
}

fn get_task(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let include_description = get_bool(args, "include_description").unwrap_or(false);
    let max_chars = get_u32(args, "max_description_chars")
        .unwrap_or(8000)
        .clamp(1, 50_000);
    let offset = get_u32(args, "description_offset").unwrap_or(0) as usize;

    let mut task = service.get_task(&task_id, include_description)?;
    let revision = task.revision;
    let mut description_meta = Value::Null;
    if include_description {
        if let Some(description) = task.description.take() {
            let total = description.chars().count();
            let start = offset.min(total);
            let slice: String = description
                .chars()
                .skip(start)
                .take(max_chars as usize)
                .collect();
            let returned = slice.chars().count();
            let next = start + returned;
            let has_more = next < total;
            task.description = Some(slice);
            description_meta = json!({
                "description_total_chars": total,
                "description_offset": start,
                "description_returned_chars": returned,
                "description_has_more": has_more,
                "next_description_offset": if has_more { Some(next) } else { None }
            });
        }
    }

    let origin_label = match task.remote.as_ref().map(|r| r.origin.as_str()) {
        Some("imported") => "禅道同步（同步导入）",
        Some("published") => "禅道关联（本地发布）",
        Some("bound") => "禅道关联（手动绑定）",
        Some(_) => "禅道关联（历史关联，方向不可证）",
        None => "本地任务，无远端关联",
    };
    let remote_summary = task.remote.as_ref().map(|r| {
        format!(
            "站点 {} #{}，远端状态 {}，可用性 {}",
            r.site_name,
            r.remote_id,
            r.raw_status.as_deref().unwrap_or("未知"),
            r.availability
        )
    });
    let text = format!(
        "任务「{}」，状态 {}，revision {}；来源：{}{}{}。",
        task.title,
        task.status.to_string(),
        revision,
        origin_label,
        remote_summary
            .as_ref()
            .map(|s| format!("（{}）", s))
            .unwrap_or_default(),
        if description_meta.is_null() {
            String::new()
        } else {
            "；正文已按大小限制返回，可用 description_offset 继续读取".to_string()
        }
    );
    Ok(tool_ok(
        json!({"task": task, "revision": revision, "description_meta": description_meta}),
        &text,
    ))
}

fn list_subtasks(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let limit = get_u32(args, "limit").unwrap_or(50).clamp(1, 200);
    let parent_id = get_str(args, "parent_id");
    let filter = json!({"tool":"wm_list_subtasks","parent_id": parent_id});
    let filter_hash = todo_core::services::filter_hash(&filter);
    let page = match get_str(args, "cursor") {
        Some(cursor) => service.read_cursor(&cursor, &filter_hash)?,
        None => 1,
    };
    let (items, total) = service.list_subtasks(parent_id.as_deref(), page, limit)?;
    let has_more = (page as u64 * limit as u64) < total;
    let next_cursor = if has_more {
        Some(service.make_cursor(&filter_hash, page + 1, 900))
    } else {
        None
    };
    Ok(tool_ok(
        json!({"items": items, "total": total, "page": page, "page_size": limit, "has_more": has_more, "next_cursor": next_cursor}),
        &format!("返回 {} 条子任务（共 {} 条）。", items.len(), total),
    ))
}

fn get_context(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let site_id =
        get_str(args, "site_id").ok_or_else(|| ServiceError::validation("缺少 site_id"))?;
    let execution_id = get_i64(args, "execution_id")
        .ok_or_else(|| ServiceError::validation("缺少 execution_id"))?;
    let context = service.get_zentao_context(&site_id, execution_id)?;
    Ok(tool_ok(
        serde_json::to_value(&context).unwrap_or(Value::Null),
        &format!(
            "执行 {} 的发布上下文：{} 个类型、{} 个成员、{} 个需求；必填：{}。",
            execution_id,
            context.types.len(),
            context.users.len(),
            context.stories.len(),
            context.required_fields.join(", ")
        ),
    ))
}

fn prepare_publish(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let fields = parse_publish_fields(args.get("fields"));
    let input = PreparePublishInput {
        task_id: get_str(args, "task_id")
            .ok_or_else(|| ServiceError::validation("缺少 task_id"))?,
        site_id: get_str(args, "site_id")
            .ok_or_else(|| ServiceError::validation("缺少 site_id"))?,
        execution_id: get_i64(args, "execution_id")
            .ok_or_else(|| ServiceError::validation("缺少 execution_id"))?,
        fields,
        expected_revision: get_i64(args, "expected_revision"),
    };
    let preview = service.prepare_publish(input)?;
    Ok(tool_ok(
        serde_json::to_value(&preview).unwrap_or(Value::Null),
        &format!(
            "发布预览已生成（{}）。缺失字段：{}；警告 {} 条。确认时请同时提交 preview_id 与 preview_hash。",
            preview.preview_id,
            if preview.missing_fields.is_empty() {
                "无".into()
            } else {
                preview.missing_fields.join(", ")
            },
            preview.warnings.len()
        ),
    ))
}

fn get_operation(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let id = get_str(args, "operation_id")
        .ok_or_else(|| ServiceError::validation("缺少 operation_id"))?;
    match service.get_operation(&id)? {
        Some(op) => Ok(tool_ok(
            serde_json::to_value(&op).unwrap_or(Value::Null),
            &format!("操作 {} 状态：{}。", op.operation_id, op.status),
        )),
        None => Err(ServiceError::not_found(format!("操作 {} 不存在", id))),
    }
}

// ---------- 写工具 ----------

fn create_task(
    handler: &McpHandler,
    args: &Value,
    data_space_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Value, ServiceError> {
    let service = handler.service();
    let title = get_str(args, "title").ok_or_else(|| ServiceError::validation("缺少 title"))?;
    let input = CreateTaskInput {
        title,
        project_id: get_str(args, "project_id"),
        description: get_str(args, "description"),
        priority: get_u32(args, "priority").map(|v| v.min(3) as u8),
        parent_id: get_str(args, "parent_id"),
    };
    let task = service.create_task_checked(
        input,
        get_str(args, "idempotency_key"),
        data_space_id,
        expected_generation,
    )?;
    let revision = task.revision;
    let text = format!("已在本地创建任务「{}」（{}）。", task.title, task.id);
    Ok(tool_ok(json!({"task": task, "revision": revision}), &text))
}

fn update_task(
    handler: &McpHandler,
    args: &Value,
    data_space_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Value, ServiceError> {
    let service = handler.service();
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let input = parse_task_update(args);
    let task = service.update_task_idempotent_checked(
        &task_id,
        input,
        get_str(args, "idempotency_key"),
        data_space_id,
        expected_generation,
    )?;
    let revision = task.revision;
    let text = format!("已更新任务「{}」，revision {}。", task.title, revision);
    Ok(tool_ok(json!({"task": task, "revision": revision}), &text))
}

fn publish_task(
    handler: &McpHandler,
    args: &Value,
    data_space_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Value, ServiceError> {
    let service = handler.service();
    let input = PublishInput {
        preview_id: get_str(args, "preview_id")
            .ok_or_else(|| ServiceError::validation("缺少 preview_id"))?,
        preview_hash: get_str(args, "preview_hash")
            .ok_or_else(|| ServiceError::validation("缺少 preview_hash"))?,
        idempotency_key: get_str(args, "idempotency_key")
            .ok_or_else(|| ServiceError::validation("缺少 idempotency_key"))?,
        data_space_id: data_space_id.map(|s| s.to_string()),
        expected_generation,
    };
    let result = service.publish_task(input)?;
    let structured = serde_json::to_value(&result).unwrap_or(Value::Null);
    match result.status.as_str() {
        "succeeded" | "pending" => Ok(tool_ok(structured, &result.message)),
        "unknown" => Ok(tool_error_with(
            service,
            ServiceError::new("REMOTE_RESULT_UNKNOWN", result.message.clone())
                .operation(result.operation_id.clone())
                .next(
                    result
                        .next_action
                        .clone()
                        .unwrap_or_else(|| "verify_operation".into()),
                ),
            structured,
        )),
        "resolved" => Ok(tool_error_with(
            service,
            ServiceError::new("OPERATION_RESOLVED", result.message.clone())
                .operation(result.operation_id.clone())
                .next("prepare_new_preview"),
            structured,
        )),
        _ => Ok(tool_error_with(
            service,
            ServiceError::new("REMOTE_CREATE_FAILED", result.message.clone())
                .operation(result.operation_id.clone())
                .retryable(result.retryable),
            structured,
        )),
    }
}

fn bind_remote_task(
    handler: &McpHandler,
    args: &Value,
    data_space_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Value, ServiceError> {
    let service = handler.service();
    let input = BindRemoteTaskInput {
        task_id: get_str(args, "task_id")
            .ok_or_else(|| ServiceError::validation("缺少 task_id"))?,
        site_id: get_str(args, "site_id")
            .ok_or_else(|| ServiceError::validation("缺少 site_id"))?,
        remote_id: get_str(args, "remote_id")
            .ok_or_else(|| ServiceError::validation("缺少 remote_id"))?,
        expected_revision: get_i64(args, "expected_revision"),
        operation_id: get_str(args, "operation_id"),
        data_space_id: data_space_id.map(|s| s.to_string()),
        expected_generation,
    };
    let result = service.bind_remote_task(input)?;
    let text = format!(
        "已绑定远端任务 {}（站点 {}），远端状态 {}。",
        result.remote.remote_id, result.remote.site_id, result.remote_state
    );
    Ok(tool_ok(
        serde_json::to_value(&result).unwrap_or(Value::Null),
        &text,
    ))
}

fn sync_now(
    handler: &McpHandler,
    args: &Value,
    data_space_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Value, ServiceError> {
    let service = handler.service();
    let input = SyncInput {
        site_id: get_str(args, "site_id"),
        scope_id: get_str(args, "scope_id"),
        mode: get_str(args, "mode"),
        data_space_id: data_space_id.map(|s| s.to_string()),
        expected_generation,
    };
    let outcome = service.sync_now(input)?;
    let structured = serde_json::to_value(&outcome).unwrap_or(Value::Null);
    let text = format!(
        "同步{}：共 {} 页，看到 {} 条，新增 {}，更新 {}，快照变化 {}，跳过 {}。{}",
        match outcome.state.as_str() {
            "succeeded" => "成功",
            "partial" => "部分成功",
            _ => "失败",
        },
        outcome.pages_done,
        outcome.tasks_seen,
        outcome.tasks_created,
        outcome.tasks_updated,
        outcome.snapshot_updates,
        outcome.tasks_skipped,
        outcome.last_error.clone().unwrap_or_default()
    );
    if outcome.state == "succeeded" {
        Ok(tool_ok(structured, &text))
    } else {
        Ok(tool_error_with(
            service,
            ServiceError::new(
                if outcome.state == "partial" {
                    "SYNC_PARTIAL"
                } else {
                    "SYNC_FAILED"
                },
                outcome
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "同步未完整成功".into()),
            )
            .retryable(true),
            structured,
        ))
    }
}

fn resolve_unknown(
    handler: &McpHandler,
    args: &Value,
    data_space_id: Option<&str>,
    expected_generation: Option<u64>,
) -> Result<Value, ServiceError> {
    let service = handler.service();
    let input =
        todo_core::ResolveUnknownOperationInput {
            operation_id: get_str(args, "operation_id")
                .ok_or_else(|| ServiceError::validation("缺少 operation_id"))?,
            data_space_id: data_space_id.map(|s| s.to_string()),
            expected_generation,
            expected_revision: Some(get_i64(args, "expected_revision").ok_or_else(|| {
                ServiceError::validation("解除 unknown 必须携带 expected_revision")
            })?),
            confirmed_not_created: get_bool(args, "confirmed_not_created").unwrap_or(false),
            reason: get_str(args, "reason").unwrap_or_default(),
            actor: get_str(args, "actor").or_else(|| Some("mcp-client".into())),
        };
    let result = service.resolve_unknown_operation(input)?;
    let text = format!(
        "操作 {} 已解除为 resolved；原操作与原因已保留。请重新预览并发布（会生成新操作链）。",
        result.operation.operation_id
    );
    Ok(tool_ok(
        serde_json::to_value(&result).unwrap_or(Value::Null),
        &text,
    ))
}

// ---------- 参数解析 ----------

fn parse_publish_fields(value: Option<&Value>) -> PublishFields {
    let Some(Value::Object(_)) = value else {
        return PublishFields::default();
    };
    let v = value.unwrap();
    PublishFields {
        task_type: get_str(v, "type").or_else(|| get_str(v, "task_type")),
        assigned_to: get_str(v, "assigned_to"),
        story_id: get_i64(v, "story_id"),
        module_id: get_i64(v, "module_id"),
        priority: get_i64(v, "priority").map(|v| v as i32),
        estimate_hours: v.get("estimate_hours").and_then(|x| x.as_f64()),
        est_started: get_str(v, "est_started"),
        deadline: get_str(v, "deadline"),
        description: get_str(v, "description"),
    }
}

fn parse_task_update(args: &Value) -> TaskUpdateInput {
    let mut input = TaskUpdateInput::default();
    if let Some(v) = args.get("title") {
        if let Some(s) = v.as_str() {
            input.title = Some(s.to_string());
        }
    }
    input.description = nullable_string(args, "description");
    input.due_date = nullable_string(args, "due_date");
    input.completed_at = nullable_string(args, "completed_at");
    input.started_at = nullable_string(args, "started_at");
    input.personal_note = nullable_string(args, "personal_note");
    if let Some(v) = args.get("time_spent") {
        input.time_spent = Some(if v.is_null() {
            None
        } else {
            v.as_i64().map(|x| x as i32)
        });
    }
    input.expected_revision = get_i64(args, "expected_revision");
    input
}

fn nullable_string(args: &Value, key: &str) -> Option<Option<String>> {
    args.get(key).map(|v| {
        if v.is_null() {
            None
        } else {
            v.as_str().map(|s| s.to_string())
        }
    })
}

pub fn get_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

pub fn get_bool(args: &Value, key: &str) -> Option<bool> {
    args.get(key).and_then(|v| v.as_bool())
}

pub fn get_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key)
        .and_then(|v| v.as_u64())
        .map(|v| v.min(u32::MAX as u64) as u32)
}

pub fn get_i64(args: &Value, key: &str) -> Option<i64> {
    args.get(key).and_then(|v| {
        v.as_i64()
            .or_else(|| v.as_u64().map(|x| x as i64))
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

pub fn get_u64(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(|v| {
        v.as_u64()
            .or_else(|| {
                v.as_i64()
                    .and_then(|x| if x >= 0 { Some(x as u64) } else { None })
            })
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    })
}

// ---------- 结果封装 ----------

fn tool_ok(structured: Value, text: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": structured,
        "isError": false
    })
}

fn tool_error(service: &Arc<WorkManagerService>, err: ServiceError) -> Value {
    let _ = service;
    tool_error_with(service, err, Value::Null)
}

fn tool_error_with(_service: &Arc<WorkManagerService>, err: ServiceError, extra: Value) -> Value {
    let message = err.message.clone();
    let structured = if extra.is_null() {
        json!({"error": err})
    } else {
        json!({"error": err, "result": extra})
    };
    json!({
        "content": [{"type": "text", "text": message}],
        "structuredContent": structured,
        "isError": true
    })
}
