//! MCP 工具定义与调度。所有写操作都调用同一 `WorkManagerService`；
//! 不暴露密码、任意 SQL、shell 或任意路径工具。

use std::sync::Arc;

use serde_json::{json, Value};

use todo_core::models::agent::{
    ClaimTaskInput, CompleteTaskInput, HeartbeatInput, LogActivityInput, RequestOwnerInput,
    UpdateProgressInput,
};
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
            "分页列出本地任务摘要（默认不含正文、派生正文与附件，绝不内联 base64，避免膨胀上下文）。需要正文时再用 wm_get_task。可按项目、状态、负责人(assignee)、阶段(stage)、来源(source)、关键字、时间、站点与远端状态筛选。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "project_id":{"type":"string"},
                "status":{"type":"string","enum":["todo","in_progress","completed"]},
                "statuses":{"type":"array","items":{"type":"string","enum":["todo","in_progress","completed"]}},
                "assignee":{"type":"string"},
                "stage":{"type":"string","enum":["planning","developing","testing","reviewing","waiting_owner","done"]},
                "source":{"type":"string","enum":["me","zentao","agent"]},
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
            "wm_list_agents",
            "列出 Agent 看板状态",
            "列出所有已注册 AI Bot 的角色、状态(idle/working/blocked)、当前任务与最后心跳时间。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"}
            }}),
        ),
        read_tool(
            "wm_get_task",
            "读取任务",
            "读取单个任务，默认返回干净、可分页的 normalized Markdown 正文（不是远端原始 HTML），并附 content 元数据与 attachments 结构化元数据（不含任何 base64）。content.source_format 表示原始格式（html/markdown/plain/unknown），local_edited/remote_desc_conflict 提示正文是否在本地编辑过、远端是否也有更新。远端图片默认只给元数据与 URI（read_state=cached/downloadable，can_fetch=true），需要真实图片时用 wm_get_attachment 按需读取；不会自动 OCR。include_raw=true 时另按同样字符上限分页返回 raw_remote_html（远端保真原文）。返回 revision 与结构化来源 remote，来源请读 remote.origin/provider，不要从标题或正文猜测。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "task_id":{"type":"string"},
                "include_description":{"type":"boolean","description":"是否返回正文，默认 true"},
                "include_raw":{"type":"boolean","description":"是否同时返回远端保真 HTML 原文，默认 false"},
                "max_description_chars":{"type":"integer","minimum":1,"maximum":50000},
                "description_offset":{"type":"integer","minimum":0}
            },"required":["task_id"]}),
        ),
        read_tool(
            "wm_get_attachment",
            "按需读取附件",
            "按 wm_get_task 返回的 attachment_id 读取单个附件。source=local 的本地粘贴图片与 source=zentao 的站内图片在字节上限内返回 MCP image content（默认 2 MiB，硬上限 5 MiB），超限返回结构化 TOO_LARGE；图片经文件魔数校验，HTML/SVG/文本不会作为位图返回，不做未请求的 OCR。站内图片通过受控通道按需读取：只使用本机 zentao-cli 已登录 profile，每次读取（含缓存命中）都先回源校验文件元数据与当前任务归属；未登录/无权限/网络失败分别返回 AUTH_REQUIRED/FORBIDDEN/REMOTE_UNAVAILABLE，401/403/404 会使相关缓存失效且不交付旧字节。AI 无需也不应知道下载地址、cookie、token 或缓存路径。source=external 只返回外链。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "task_id":{"type":"string"},
                "attachment_id":{"type":"string"},
                "max_bytes":{"type":"integer","minimum":1,"maximum":5242880}
            },"required":["task_id","attachment_id"]}),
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
            "创建本地任务。HTTP 模式下必须携带 data_space_id + expected_generation；stdio 直连模式可省略。可指定 agent（记录到 task_activity）、assignee、source、stage、progress、external_ref。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "title":{"type":"string"},
                "agent":{"type":"string"},
                "project_id":{"type":"string"},
                "description":{"type":"string"},
                "description_format":{"type":"string","enum":["markdown","plain"],"description":"正文格式，默认 markdown；不接受 html"},
                "description_markdown":{"type":"string","description":"description 的兼容别名；不得与 description 同时传入"},
                "priority":{"type":"integer","minimum":0,"maximum":3},
                "parent_id":{"type":"string"},
                "assignee":{"type":"string"},
                "source":{"type":"string","enum":["me","zentao","agent"]},
                "stage":{"type":"string","enum":["planning","developing","testing","reviewing","waiting_owner","done"]},
                "progress":{"type":"integer","minimum":0,"maximum":100},
                "external_ref":{"type":"string"},
                "idempotency_key":{"type":"string"}
            },"required":["title"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_claim_task",
            "认领任务",
            "Bot 认领任务：设置 assignee=agent、stage=planning（或指定阶段），自动将 todo 转为 in_progress 并记录 task_activity 与 agents 状态。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "agent":{"type":"string"},
                "stage":{"type":"string","enum":["planning","developing","testing","reviewing","waiting_owner","done"]},
                "message":{"type":"string"}
            },"required":["task_id","agent"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_update_progress",
            "更新任务进度与阶段",
            "Bot 更新任务进度(0-100)与阶段(stage)，并写入 task_activity 与更新心跳。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "agent":{"type":"string"},
                "progress":{"type":"integer","minimum":0,"maximum":100},
                "stage":{"type":"string","enum":["planning","developing","testing","reviewing","waiting_owner","done"]},
                "message":{"type":"string"}
            },"required":["task_id","agent"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_log_activity",
            "记录任务活动日志",
            "Bot 为任务写入一条活动日志（task_activity）。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "agent":{"type":"string"},
                "message":{"type":"string"},
                "kind":{"type":"string","enum":["claim","stage","progress","log","request_owner","complete"]}
            },"required":["task_id","agent","message"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_request_owner",
            "请求主人确认",
            "将任务转为 stage=waiting_owner、assignee=me，置顶到「我的待办」，并写明需要主人做什么。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "agent":{"type":"string"},
                "message":{"type":"string"}
            },"required":["task_id","agent","message"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_complete_task",
            "完成任务",
            "Bot 标记任务完成：走统一状态流转(completed)，设置 progress=100、stage=done，释放 Agent 当前任务并写入 task_activity。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "agent":{"type":"string"},
                "message":{"type":"string"}
            },"required":["task_id","agent"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_heartbeat",
            "上报 Agent 心跳",
            "更新 agents 表中 Bot 的角色、状态(idle/working/blocked)、当前任务与最后心跳时间。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "agent":{"type":"string"},
                "role":{"type":"string"},
                "status":{"type":"string","enum":["idle","working","blocked"]},
                "current_task_id":{"type":"string"}
            },"required":["agent"]}),
            false,
        ));
        tools.push(write_tool(
            "wm_update_task",
            "更新本地任务",
            "必须携带 data_space_id + expected_generation。只修改本地，不触碰远端禅道。按 expected_revision 做乐观并发更新；null 表示清空，缺省表示不修改。写入正文时 description_format 只接受 markdown（默认）或 plain，拒绝 html；可用 description_markdown 别名（不得与 description 同时传入）。",
            json!({"type":"object","properties":{
                "data_space_id":{"type":"string"},
                "expected_generation":{"type":"integer","minimum":1},
                "task_id":{"type":"string"},
                "expected_revision":{"type":"integer"},
                "title":{"type":["string","null"]},
                "description":{"type":["string","null"]},
                "description_format":{"type":"string","enum":["markdown","plain"],"description":"正文格式，默认 markdown；不接受 html"},
                "description_markdown":{"type":["string","null"],"description":"description 的兼容别名；不得与 description 同时传入"},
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
    let mut permissions = service.mcp_config().permissions;
    if handler.is_direct() {
        permissions.tasks_write_local = true;
    }
    let mut data_space_id = get_str(&args, "data_space_id");
    let mut expected_generation = get_u64(&args, "expected_generation");

    // 读请求可省略绑定；若提供则必须与当前空间/generation 一致。
    if let Err(err) =
        service.validate_optional_binding(data_space_id.as_deref(), expected_generation)
    {
        return Ok(tool_error(service, err));
    }

    let (is_write, allowed, permission_name) = match call.name.as_str() {
        "wm_create_task" | "wm_update_task" | "wm_claim_task" | "wm_update_progress"
        | "wm_log_activity" | "wm_request_owner" | "wm_complete_task" | "wm_heartbeat" => (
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
    // HTTP 模式下所有写工具必须显式携带 data_space_id + expected_generation；
    // stdio 直连模式下若未传则自动补全当前空间身份（若传了仍校验）。
    if is_write {
        if handler.is_direct() && (data_space_id.is_none() || expected_generation.is_none()) {
            let (cur_space, cur_gen) = service.space_identity();
            if data_space_id.is_none() {
                data_space_id = Some(cur_space);
            }
            if expected_generation.is_none() {
                expected_generation = Some(cur_gen);
            }
        }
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
        "wm_list_agents" => list_agents(handler),
        "wm_get_task" => get_task(handler, &args),
        "wm_get_attachment" => get_attachment(handler, &args),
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
        "wm_claim_task" => claim_task(handler, &args),
        "wm_update_progress" => update_progress(handler, &args),
        "wm_log_activity" => log_activity(handler, &args),
        "wm_request_owner" => request_owner(handler, &args),
        "wm_complete_task" => complete_task(handler, &args),
        "wm_heartbeat" => heartbeat(handler, &args),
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
    let statuses = match (args.get("statuses"), get_str(args, "status")) {
        (Some(Value::Array(arr)), _) => {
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
        (_, Some(s)) => Some(vec![s
            .parse::<TaskStatus>()
            .map_err(|_| ServiceError::validation(format!("非法状态：{s}")))?]),
        _ => None,
    };
    let filter = json!({
        "tool":"wm_list_tasks",
        "project_id": args.get("project_id"),
        "status": args.get("status"),
        "statuses": args.get("statuses"),
        "assignee": args.get("assignee"),
        "stage": args.get("stage"),
        "source": args.get("source"),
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
        assignee: get_str(args, "assignee"),
        stage: get_str(args, "stage"),
        source: get_str(args, "source"),
    };
    let result = service.list_tasks(query)?;
    // MCP 列表默认不返回正文、派生正文与附件（base64）。
    let mut items = result.items;
    for task in items.iter_mut() {
        task.description = None;
        task.description_markdown = None;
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
    let include_description = get_bool(args, "include_description").unwrap_or(true);
    let include_raw = get_bool(args, "include_raw").unwrap_or(false);
    let max_chars = get_u32(args, "max_description_chars")
        .unwrap_or(8000)
        .clamp(1, 50_000) as usize;
    let offset = get_u32(args, "description_offset").unwrap_or(0) as usize;

    let mut task = service.get_task(&task_id, false)?;
    let revision = task.revision;
    let view = service.get_task_content(&task_id, include_raw)?;

    let mut description_meta = Value::Null;
    if include_description {
        let (slice, meta) =
            paginate_text(&view.normalized_markdown, offset, max_chars, "description");
        task.description = Some(slice);
        description_meta = meta;
    } else {
        task.description = None;
    }
    // 派生正文已经在 description 中以干净 Markdown 返回；不重复、不夹带 base64。
    task.description_markdown = None;
    task.attachments = None;

    let content = json!({
        "format": "markdown",
        "source_format": view.content_format,
        "derived_from_html": view.derived_from_html,
        "raw_available": view.raw_available,
        "local_edited": view.local_edited,
        "remote_desc_conflict": view.remote_desc_conflict,
        "normalized_markdown_chars": view.normalized_markdown.chars().count(),
    });

    let raw = if include_raw {
        match view.raw_remote_html.as_deref() {
            Some(text) => {
                let (slice, meta) = paginate_text(text, offset, max_chars, "raw");
                json!({"available": true, "text": slice, "meta": meta})
            }
            None => json!({"available": false, "text": Value::Null, "meta": Value::Null}),
        }
    } else {
        Value::Null
    };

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
    let attachment_hint = if view.attachments.is_empty() {
        "无附件".to_string()
    } else {
        let ids: Vec<String> = view
            .attachments
            .iter()
            .take(10)
            .map(|a| {
                format!(
                    "{}（source={}, read_state={}）",
                    a.id, a.source, a.read_state
                )
            })
            .collect();
        format!(
            "共 {} 个附件：{}；附件不会内联 base64，请用 wm_get_attachment 按需读取（站内图片需要已登录的 zentao-cli profile，未登录会返回 AUTH_REQUIRED）",
            view.attachments.len(),
            ids.join("、")
        )
    };
    let excerpt = if include_description {
        let trimmed = view.normalized_markdown.trim();
        let total = trimmed.chars().count();
        let head: String = trimmed.chars().take(200).collect();
        if total > 200 {
            format!("；Markdown 摘要：{}…", head)
        } else if total > 0 {
            format!("；Markdown 摘要：{}", head)
        } else {
            "；正文为空".to_string()
        }
    } else {
        "；正文未返回（include_description=false）".to_string()
    };
    let text = format!(
        "任务「{}」，状态 {}，revision {}；来源：{}{}。正文格式 markdown（源 {}，由 HTML 派生：{}，本地编辑过：{}，远端正文冲突：{}）{}{}。",
        task.title,
        task.status.to_string(),
        revision,
        origin_label,
        remote_summary
            .as_ref()
            .map(|s| format!("（{}）", s))
            .unwrap_or_default(),
        view.content_format,
        view.derived_from_html,
        view.local_edited,
        view.remote_desc_conflict,
        excerpt,
        if attachment_hint.is_empty() {
            String::new()
        } else {
            format!("；{}", attachment_hint)
        }
    );

    let activities = service.list_task_activities(&task_id, Some(50)).unwrap_or_default();

    Ok(tool_ok(
        json!({
            "task": task,
            "revision": revision,
            "content": content,
            "attachments": view.attachments,
            "activities": activities,
            "description_meta": description_meta,
            "raw": raw,
        }),
        &text,
    ))
}

/// 按字符分页，返回切片与统一的 meta（description_* / raw_*）。
fn paginate_text(text: &str, offset: usize, max_chars: usize, prefix: &str) -> (String, Value) {
    let total = text.chars().count();
    let start = offset.min(total);
    let slice: String = text.chars().skip(start).take(max_chars).collect();
    let returned = slice.chars().count();
    let next = start + returned;
    let has_more = next < total;
    let mut meta = serde_json::Map::new();
    meta.insert(format!("{}_total_chars", prefix), json!(total));
    meta.insert(format!("{}_offset", prefix), json!(start));
    meta.insert(format!("{}_returned_chars", prefix), json!(returned));
    meta.insert(format!("{}_has_more", prefix), json!(has_more));
    meta.insert(
        format!("next_{}_offset", prefix),
        if has_more { json!(next) } else { Value::Null },
    );
    (slice, Value::Object(meta))
}

/// 单个附件的读取结果。工具与 MCP `resources/read` 共用。
pub struct AttachmentRead {
    pub attachment: todo_core::AttachmentMeta,
    pub size_bytes: Option<u64>,
    pub mime: Option<String>,
    /// 本地图片或已受控拉取的站内图片才有值。
    pub data_base64: Option<String>,
    pub read_state: String,
    pub remote_url: Option<String>,
    pub sha256: Option<String>,
    pub from_cache: bool,
    pub message: String,
    /// 业务失败（AUTH_REQUIRED/FORBIDDEN/TOO_LARGE/…）；不伪装成协议断线。
    pub error: Option<ServiceError>,
}

/// 按需读取附件。站内图片走受控下载；绝不读取或输出凭据、不做 OCR。
pub fn read_attachment(
    service: &Arc<WorkManagerService>,
    task_id: &str,
    attachment_id: &str,
    max_bytes: Option<u64>,
) -> Result<AttachmentRead, ServiceError> {
    let view = service.get_task_content(task_id, false)?;
    let attachment = view
        .attachments
        .iter()
        .find(|a| a.id == attachment_id)
        .cloned()
        .ok_or_else(|| {
            ServiceError::not_found(format!("附件 {} 不存在或不属于该任务", attachment_id))
        })?;
    // 默认 2 MiB，硬上限 5 MiB。
    let limit = max_bytes
        .unwrap_or(2 * 1024 * 1024)
        .clamp(1, 5 * 1024 * 1024);
    match attachment.source.as_str() {
        "local" => {
            let index = attachment
                .local_index
                .ok_or_else(|| ServiceError::validation("本地附件缺少索引"))?;
            let raw = service
                .with_db(|db| db.get_task(task_id))?
                .attachments
                .unwrap_or_default();
            let items: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            let url = items
                .get(index)
                .ok_or_else(|| ServiceError::not_found("本地附件数据已不存在"))?;
            let (mime, data) = url
                .strip_prefix("data:")
                .and_then(|rest| rest.split_once(";base64,"))
                .map(|(m, d)| (m.trim().to_string(), d.trim().to_string()))
                .ok_or_else(|| ServiceError::validation("本地附件不是可直接读取的 base64 图片"))?;
            let size = todo_core::services::content::estimate_base64_bytes(&data);
            if size > limit {
                return Ok(AttachmentRead {
                    attachment,
                    size_bytes: Some(size),
                    mime: Some(mime),
                    data_base64: None,
                    read_state: "too_large".into(),
                    remote_url: None,
                    sha256: None,
                    from_cache: false,
                    message: format!(
                        "附件约 {} 字节，超过本次上限 {} 字节；可提高 max_bytes（硬上限 5 MiB）",
                        size, limit
                    ),
                    error: Some(ServiceError::new(
                        "ATTACHMENT_TOO_LARGE",
                        format!(
                            "附件约 {} 字节，超过本次上限 {} 字节；可提高 max_bytes（硬上限 5 MiB）",
                            size, limit
                        ),
                    )),
                });
            }
            Ok(AttachmentRead {
                attachment,
                size_bytes: Some(size),
                mime: Some(mime),
                data_base64: Some(data),
                read_state: "inline_base64".into(),
                remote_url: None,
                sha256: None,
                from_cache: false,
                message: format!("返回本地图片（约 {} 字节）", size),
                error: None,
            })
        }
        "zentao" => match service.fetch_task_attachment(task_id, attachment_id, Some(limit)) {
            Ok(fetched) => Ok(AttachmentRead {
                attachment: attachment.clone(),
                size_bytes: Some(fetched.size_bytes),
                mime: Some(fetched.mime.clone()),
                data_base64: Some(todo_core::services::remote_file::base64_encode(
                    &fetched.data,
                )),
                read_state: fetched.read_state.clone(),
                remote_url: attachment.remote_url.clone(),
                sha256: Some(fetched.sha256.clone()),
                from_cache: fetched.from_cache,
                message: format!(
                    "已{}禅道图片（{}，{} 字节，sha256 {}）。",
                    if fetched.from_cache {
                        "从本地缓存读取"
                    } else {
                        "受控下载"
                    },
                    fetched.mime,
                    fetched.size_bytes,
                    &fetched.sha256[..16.min(fetched.sha256.len())]
                ),
                error: None,
            }),
            Err(err) => Ok(AttachmentRead {
                attachment: attachment.clone(),
                size_bytes: attachment.size_bytes,
                mime: attachment.mime.clone(),
                data_base64: None,
                read_state: err.code.to_ascii_lowercase(),
                remote_url: attachment.remote_url.clone(),
                sha256: None,
                from_cache: false,
                message: err.message.clone(),
                error: Some(err),
            }),
        },
        _ => Ok(AttachmentRead {
            attachment: attachment.clone(),
            size_bytes: attachment.size_bytes,
            mime: attachment.mime.clone(),
            data_base64: None,
            read_state: "external_url".into(),
            remote_url: attachment.remote_url.clone(),
            sha256: None,
            from_cache: false,
            message: "外站图片仅提供链接，不代理下载".into(),
            error: None,
        }),
    }
}

fn get_attachment(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let service = handler.service();
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let attachment_id = get_str(args, "attachment_id")
        .ok_or_else(|| ServiceError::validation("缺少 attachment_id"))?;
    let max_bytes = get_u64(args, "max_bytes");
    let read = read_attachment(service, &task_id, &attachment_id, max_bytes)?;
    let structured = json!({
        "task_id": task_id,
        "attachment": read.attachment,
        "read_state": read.read_state,
        "mime": read.mime,
        "size_bytes": read.size_bytes,
        "sha256": read.sha256,
        "from_cache": read.from_cache,
        "remote_url": read.remote_url,
        "message": read.message,
    });
    if let Some(err) = read.error {
        // 业务失败也保留附件元数据与稳定错误码在 structuredContent 顶层，
        // 文本模型可直接读到 read_state / error.code / next_action。
        let message = err.message.clone();
        let mut structured = structured;
        if let Some(obj) = structured.as_object_mut() {
            obj.insert(
                "error".into(),
                serde_json::to_value(&err).unwrap_or(Value::Null),
            );
        }
        return Ok(json!({
            "content": [{"type": "text", "text": message}],
            "structuredContent": structured,
            "isError": true
        }));
    }
    match read.data_base64 {
        Some(data) => {
            let mime = read
                .mime
                .clone()
                .unwrap_or_else(|| "application/octet-stream".into());
            Ok(json!({
                "content": [
                    {"type": "image", "data": data, "mimeType": mime},
                    {"type": "text", "text": read.message}
                ],
                "structuredContent": structured,
                "isError": false
            }))
        }
        None => Ok(tool_ok(structured, &read.message)),
    }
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
    let agent = get_str(args, "agent");
    let description = take_task_description(args)?;
    let format = description_format_of(args)?;
    let source = get_str(args, "source").or_else(|| agent.as_ref().map(|_| "agent".to_string()));
    let assignee = get_str(args, "assignee").or_else(|| agent.clone());
    let input = CreateTaskInput {
        title,
        project_id: get_str(args, "project_id"),
        description,
        priority: get_u32(args, "priority").map(|v| v.min(3) as u8),
        parent_id: get_str(args, "parent_id"),
        assignee,
        source,
        progress: get_u32(args, "progress").map(|v| v as i32),
        stage: get_str(args, "stage"),
        external_ref: get_str(args, "external_ref"),
    };
    let task = service.create_task_with_content_format(
        input,
        get_str(args, "idempotency_key"),
        data_space_id,
        expected_generation,
        Some(format),
    )?;
    if let Some(ref actor) = agent {
        let _ = service.log_activity(LogActivityInput {
            task_id: task.id.clone(),
            agent: actor.clone(),
            message: format!("创建任务「{}」", task.title),
            kind: Some("log".into()),
        });
    }
    let revision = task.revision;
    let text = format!(
        "已在本地创建任务「{}」（{}），正文格式 {}。",
        task.title, task.id, format
    );
    Ok(tool_ok(json!({"task": task, "revision": revision}), &text))
}

fn list_agents(handler: &McpHandler) -> Result<Value, ServiceError> {
    let agents = handler.service().list_agents()?;
    let total = agents.len();
    Ok(tool_ok(
        json!({"items": agents, "total": total}),
        &format!("共 {} 个已注册 Agent。", total),
    ))
}

fn claim_task(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let agent = get_str(args, "agent").ok_or_else(|| ServiceError::validation("缺少 agent"))?;
    let task = handler.service().claim_task(ClaimTaskInput {
        task_id,
        agent: agent.clone(),
        stage: get_str(args, "stage"),
        message: get_str(args, "message"),
    })?;
    let revision = task.revision;
    Ok(tool_ok(
        json!({"task": task, "revision": revision}),
        &format!("{} 已认领任务「{}」。", agent, task.title),
    ))
}

fn update_progress(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let agent = get_str(args, "agent").ok_or_else(|| ServiceError::validation("缺少 agent"))?;
    let progress = args
        .get("progress")
        .and_then(|v| v.as_i64())
        .map(|v| v as i32);
    let task = handler.service().update_progress(UpdateProgressInput {
        task_id,
        agent: agent.clone(),
        progress,
        stage: get_str(args, "stage"),
        message: get_str(args, "message"),
    })?;
    let revision = task.revision;
    Ok(tool_ok(
        json!({"task": task, "revision": revision}),
        &format!(
            "{} 更新任务「{}」进度为 {}%（stage={}）。",
            agent,
            task.title,
            task.progress,
            task.stage.as_deref().unwrap_or("-")
        ),
    ))
}

fn log_activity(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let agent = get_str(args, "agent").ok_or_else(|| ServiceError::validation("缺少 agent"))?;
    let message =
        get_str(args, "message").ok_or_else(|| ServiceError::validation("缺少 message"))?;
    let activity = handler.service().log_activity(LogActivityInput {
        task_id,
        agent: agent.clone(),
        message,
        kind: get_str(args, "kind"),
    })?;
    Ok(tool_ok(
        json!({"activity": activity}),
        &format!("{} 已记录活动日志。", agent),
    ))
}

fn request_owner(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let agent = get_str(args, "agent").ok_or_else(|| ServiceError::validation("缺少 agent"))?;
    let message =
        get_str(args, "message").ok_or_else(|| ServiceError::validation("缺少 message"))?;
    let task = handler.service().request_owner(RequestOwnerInput {
        task_id,
        agent: agent.clone(),
        message: message.clone(),
    })?;
    let revision = task.revision;
    Ok(tool_ok(
        json!({"task": task, "revision": revision}),
        &format!(
            "{} 已将任务「{}」转交主人确认：{}",
            agent, task.title, message
        ),
    ))
}

fn complete_task(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let task_id =
        get_str(args, "task_id").ok_or_else(|| ServiceError::validation("缺少 task_id"))?;
    let agent = get_str(args, "agent").ok_or_else(|| ServiceError::validation("缺少 agent"))?;
    let task = handler
        .service()
        .complete_task_by_agent(CompleteTaskInput {
            task_id,
            agent: agent.clone(),
            message: get_str(args, "message"),
        })?;
    let revision = task.revision;
    Ok(tool_ok(
        json!({"task": task, "revision": revision}),
        &format!("{} 已完成任务「{}」。", agent, task.title),
    ))
}

fn heartbeat(handler: &McpHandler, args: &Value) -> Result<Value, ServiceError> {
    let agent = get_str(args, "agent").ok_or_else(|| ServiceError::validation("缺少 agent"))?;
    let info = handler.service().upsert_agent_heartbeat(HeartbeatInput {
        agent: agent.clone(),
        role: get_str(args, "role"),
        status: get_str(args, "status"),
        current_task_id: get_str(args, "current_task_id"),
    })?;
    Ok(tool_ok(
        json!({"agent": info}),
        &format!("已更新 {} 心跳（status={}）。", info.name, info.status),
    ))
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
    let has_alias = args.get("description_markdown").is_some();
    let has_description = args.get("description").is_some();
    if has_alias && has_description {
        return Err(ServiceError::validation(
            "description 与 description_markdown 不能同时传入",
        ));
    }
    // 即使没有正文，也先校验 description_format：html 一律拒绝。
    let format = description_format_of(args)?;
    let mut input = parse_task_update(args);
    if has_alias {
        // 别名与 description 同义；显式 null 表示清空。
        input.description = Some(get_str(args, "description_markdown"));
    }
    if has_alias || has_description {
        input.content_format = Some(format.to_string());
    }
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

/// 读取 `description` 或兼容别名 `description_markdown`；两者同时传视为冲突。
fn take_task_description(args: &Value) -> Result<Option<String>, ServiceError> {
    let has_alias = args.get("description_markdown").is_some();
    let has_description = args.get("description").is_some();
    if has_alias && has_description {
        return Err(ServiceError::validation(
            "description 与 description_markdown 不能同时传入",
        ));
    }
    if has_alias {
        Ok(get_str(args, "description_markdown"))
    } else {
        Ok(get_str(args, "description"))
    }
}

/// 正文格式契约：只接受 markdown（默认）与 plain，明确拒绝 html。
fn description_format_of(args: &Value) -> Result<&'static str, ServiceError> {
    let raw = get_str(args, "description_format")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());
    match raw.as_deref() {
        None | Some("markdown") | Some("md") => Ok("markdown"),
        Some("plain") | Some("text") => Ok("plain"),
        Some("html") => Err(ServiceError::validation(
            "不接受 html 正文；请使用 description_format=markdown 或 plain",
        )),
        Some(other) => Err(ServiceError::validation(format!(
            "未知 description_format：{other}（只支持 markdown / plain）"
        ))),
    }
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
