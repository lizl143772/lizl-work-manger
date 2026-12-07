//! 发布服务：本地草稿 → 预览 → 持久 outbox → 创建 → GET 核验 → 回填映射。
//!
//! 结果未知（超时/中断/核验失败）一律标记 unknown，并保留原 operation；
//! 重试必须先核查或显式绑定，不能盲目补发。

use serde_json::json;

use crate::models::integration::{
    BindRemoteTaskInput, BindRemoteTaskResult, CreateRemoteTaskPayload, OperationInfo,
    PreparePublishInput, PublishInput, PublishPreview, PublishResult, RemoteRef,
};
use crate::services::{ServiceError, ServiceResult, WorkManagerService};
use crate::storage::integration::{content_hash, new_id, OutboxRow};

const PREVIEW_TTL_SECONDS: i64 = 600;

const SUPPORTED_CREATE_FIELDS: &[&str] = &[
    "name",
    "executionID",
    "type",
    "assignedTo",
    "estStarted",
    "deadline",
    "pri",
    "estimate",
    "module",
    "story",
    "desc",
    "parent",
];

pub(crate) fn prepare_publish_impl(
    service: &WorkManagerService,
    input: PreparePublishInput,
) -> ServiceResult<PublishPreview> {
    let (snap, site, task) = {
        let guard = service.state_lock();
        let snap = guard.snapshot();
        let site = guard.db.get_site(&input.site_id)?;
        let task = guard.db.get_task(&input.task_id)?;
        if task.deleted_at.is_some() {
            return Err(ServiceError::conflict("任务已在回收站，不能发布"));
        }
        if let Some(expected) = input.expected_revision {
            if expected != task.revision {
                return Err(ServiceError::stale_revision(format!(
                    "任务 revision 已从 {} 变为 {}，请刷新后重试",
                    expected, task.revision
                )));
            }
        }
        if let Some(link) = guard.db.get_link_for_task(&task.id)? {
            if link.availability != "ignored" {
                return Err(ServiceError::conflict(format!(
                    "任务已关联远端 {}（站点 {}），不能重复发布",
                    link.remote_id, link.site_id
                )));
            }
        }
        if let Some(active) = guard
            .db
            .find_active_outbox_for_task(&snap.space_id, &task.id)?
        {
            return Err(ServiceError::conflict("任务已有未完成的发布操作")
                .operation(active.operation_id)
                .next("get_operation"));
        }
        (snap, site, task)
    };

    if input.execution_id <= 0 {
        return Err(ServiceError::validation("请选择合法的执行"));
    }

    // 网络调用在数据空间锁之外。
    let context = service
        .adapter()
        .get_context(&site, input.execution_id)
        .map_err(ServiceError::from)?;

    let mut missing_fields = Vec::new();
    let mut warnings = context.warnings.clone();

    if task.title.trim().is_empty() {
        missing_fields.push("name".to_string());
    }
    if input.execution_id <= 0 {
        missing_fields.push("executionID".to_string());
    }

    for required in &context.required_fields {
        if !SUPPORTED_CREATE_FIELDS.contains(&required.as_str())
            && !missing_fields.contains(required)
        {
            warnings.push(format!(
                "站点提示必填字段「{}」，但当前 CLI create 契约未公开该字段，无法在此填写",
                required
            ));
        }
    }

    let fields = &input.fields;
    if let Some(task_type) = fields.task_type.as_deref().filter(|v| !v.trim().is_empty()) {
        if !context.types.is_empty() && !context.types.iter().any(|o| o.value == task_type) {
            return Err(ServiceError::validation(format!(
                "任务类型「{}」不在站点可选范围内",
                task_type
            )));
        }
    }
    if let Some(assignee) = fields
        .assigned_to
        .as_deref()
        .filter(|v| !v.trim().is_empty())
    {
        if context.users.is_empty() {
            warnings.push("无法获取执行成员，负责人将由禅道服务端校验".into());
        } else if !context.users.iter().any(|o| o.value == assignee) {
            return Err(ServiceError::validation(format!(
                "负责人「{}」不是该执行的成员",
                assignee
            )));
        }
    }
    if let Some(story_id) = fields.story_id {
        if !context.stories.is_empty()
            && !context
                .stories
                .iter()
                .any(|o| o.value == story_id.to_string())
        {
            return Err(ServiceError::validation(format!(
                "需求 {} 不在该执行的可关联范围内",
                story_id
            )));
        } else if context.stories.is_empty() {
            warnings.push("无法获取执行需求列表，需求关联将由禅道服务端校验".into());
        }
    }
    if let Some(priority) = fields.priority {
        if !(1..=4).contains(&priority) {
            return Err(ServiceError::validation(
                "禅道优先级必须是 1..4（1 最紧急）",
            ));
        }
    }
    if let Some(estimate) = fields.estimate_hours {
        if estimate < 0.0 {
            return Err(ServiceError::validation("预计工时不能为负数"));
        }
    }

    // 发布方向格式契约：禅道 desc 是富文本字段，本地 Markdown 不能原样直发，
    // 否则 `#`/`-` 会被当普通文本。这里统一在预览阶段转换，预览里看到的就是
    // 实际发出去的字符串；不绕过既有预览/幂等/权限链路。
    let description = match fields.description.clone() {
        Some(explicit) => Some(explicit),
        None => match task.description.clone() {
            Some(text) => {
                let format =
                    crate::services::content::ContentFormat::parse(task.content_format.as_deref());
                match format {
                    crate::services::content::ContentFormat::Html => Some(text),
                    crate::services::content::ContentFormat::Markdown => {
                        warnings
                            .push("本地正文为 Markdown，已在预览中转换为基础 HTML 后发布".into());
                        Some(crate::services::content::markdown_to_html(&text))
                    }
                    crate::services::content::ContentFormat::Plain => {
                        warnings.push("本地正文为纯文本，已在预览中转换为基础 HTML 后发布".into());
                        Some(crate::services::content::markdown_to_html(&text))
                    }
                    crate::services::content::ContentFormat::Unknown => {
                        if crate::services::content::looks_like_html(&text) {
                            Some(text)
                        } else {
                            warnings.push(
                                "本地正文格式未知且不含 HTML 结构，已在预览中按纯文本转换为 HTML"
                                    .into(),
                            );
                            Some(crate::services::content::markdown_to_html(&text))
                        }
                    }
                }
            }
            None => None,
        },
    };

    let payload = CreateRemoteTaskPayload {
        name: task.title.clone(),
        execution_id: input.execution_id,
        task_type: fields.task_type.clone(),
        assigned_to: fields.assigned_to.clone(),
        est_started: fields.est_started.clone(),
        deadline: fields.deadline.clone(),
        priority: fields.priority,
        estimate_hours: fields.estimate_hours,
        module_id: fields.module_id,
        story_id: fields.story_id,
        description,
        parent_id: None,
    };
    let payload_json = serde_json::to_string(&payload)
        .map_err(|e| ServiceError::validation(format!("发布内容无法序列化：{e}")))?;
    let preview_hash = content_hash(&payload_json);
    let preview = PublishPreview {
        preview_id: new_id(),
        preview_hash,
        task_id: task.id.clone(),
        task_revision: task.revision,
        site_id: site.id.clone(),
        execution_id: input.execution_id,
        expires_at: (chrono::Utc::now() + chrono::Duration::seconds(PREVIEW_TTL_SECONDS))
            .to_rfc3339(),
        missing_fields,
        warnings,
        required_scope: vec!["zentao:publish".into()],
        normalized_payload: payload,
    };

    {
        let guard = service.state_lock();
        if guard.snapshot().space_id != snap.space_id
            || guard.snapshot().generation != snap.generation
        {
            return Err(ServiceError::data_space_changed(
                "准备发布期间数据空间已切换，请重试",
            ));
        }
        guard.db.save_preview(&preview)?;
        let _ = guard.db.delete_expired_previews();
    }

    Ok(preview)
}

pub(crate) fn publish_task_impl(
    service: &WorkManagerService,
    input: PublishInput,
) -> ServiceResult<PublishResult> {
    let (snap, site, task, preview) = {
        let guard = service.state_lock();
        let snap = guard.snapshot();
        if let Some(space_id) = input.data_space_id.as_deref() {
            if space_id != snap.space_id {
                return Err(ServiceError::data_space_changed(
                    "data_space_id 与当前数据空间不一致",
                ));
            }
        }
        if let Some(generation) = input.expected_generation {
            if generation != snap.generation {
                return Err(ServiceError::data_space_changed(
                    "generation 已变化，请重新读取 wm_app_info",
                ));
            }
        }

        let preview = guard
            .db
            .get_preview(&input.preview_id)?
            .ok_or_else(|| ServiceError::not_found("发布预览不存在或已被清理"))?;
        if preview.expires_at < chrono::Utc::now().to_rfc3339() {
            return Err(ServiceError::validation("发布预览已过期，请重新预览"));
        }
        if preview.preview_hash != input.preview_hash {
            return Err(ServiceError::conflict("预览内容已变化，请重新预览"));
        }

        // 幂等：同 key + 同 payload 直接返回原 operation，绝不再次调用创建。
        if let Some(row) = guard
            .db
            .find_outbox_by_key(&snap.space_id, &input.idempotency_key)?
        {
            if row.payload_hash != preview.preview_hash {
                return Err(ServiceError::idempotency_conflict(
                    "idempotency_key 已用于不同的发布内容",
                ));
            }
            return Ok(outbox_to_result(&row, &guard.db));
        }

        let task = guard.db.get_task(&preview.task_id)?;
        if task.deleted_at.is_some() {
            return Err(ServiceError::conflict("任务已在回收站，不能发布"));
        }
        if task.revision != preview.task_revision {
            return Err(ServiceError::stale_revision(format!(
                "任务在预览后被修改（revision {} → {}），请重新预览",
                preview.task_revision, task.revision
            )));
        }
        if let Some(link) = guard.db.get_link_for_task(&task.id)? {
            if link.availability != "ignored" {
                return Err(ServiceError::conflict("任务已关联远端，不能重复发布"));
            }
        }
        if let Some(active) = guard
            .db
            .find_active_outbox_for_task(&snap.space_id, &task.id)?
        {
            return Err(ServiceError::conflict("任务已有未完成的发布操作")
                .operation(active.operation_id)
                .next("get_operation"));
        }
        let site = guard.db.get_site(&preview.site_id)?;
        (snap, site, task, preview)
    };

    let payload_json = serde_json::to_string(&preview.normalized_payload)
        .map_err(|e| ServiceError::validation(format!("发布内容无法序列化：{e}")))?;
    let operation_id = new_id();
    let request_json = json!({
        "task_id": task.id,
        "site_id": site.id,
        "execution_id": preview.execution_id,
        "payload": preview.normalized_payload,
    })
    .to_string();

    {
        let guard = service.state_lock();

        // 在真正写入 outbox 前再检查一次，关闭“检查后、写入前”的并发窗口：
        // 同一 idempotency_key 只产生一个 operation；任务 revision/关联也不能被抢跑。
        if let Some(row) = guard
            .db
            .find_outbox_by_key(&snap.space_id, &input.idempotency_key)?
        {
            if row.payload_hash != preview.preview_hash {
                return Err(ServiceError::idempotency_conflict(
                    "idempotency_key 已用于不同的发布内容",
                ));
            }
            return Ok(outbox_to_result(&row, &guard.db));
        }
        if let Some(active) = guard
            .db
            .find_active_outbox_for_task(&snap.space_id, &task.id)?
        {
            return Err(ServiceError::conflict("任务已有未完成的发布操作")
                .operation(active.operation_id)
                .next("get_operation"));
        }
        let current = guard.db.get_task(&task.id)?;
        if current.revision != preview.task_revision {
            return Err(ServiceError::stale_revision(format!(
                "任务在预览后被修改（revision {} → {}），请重新预览",
                preview.task_revision, current.revision
            )));
        }
        if let Some(link) = guard.db.get_link_for_task(&task.id)? {
            if link.availability != "ignored" {
                return Err(ServiceError::conflict("任务已关联远端，不能重复发布"));
            }
        }

        let supersedes_operation_id = guard
            .db
            .latest_resolved_operation_for_task(&snap.space_id, &task.id)?;
        guard.db.insert_outbox(
            &operation_id,
            &snap.space_id,
            &task.id,
            &site.id,
            None,
            &input.idempotency_key,
            &preview.preview_hash,
            &payload_json,
            Some(preview.task_revision),
            supersedes_operation_id.as_deref(),
        )?;
        guard.db.upsert_operation(
            &operation_id,
            "publish",
            "pending",
            Some(&task.id),
            Some(&site.id),
            None,
            Some(&request_json),
            None,
            None,
            None,
            true,
            None,
        )?;
        guard
            .db
            .update_outbox(&operation_id, "sending", 1, None, None, None)?;
        guard.db.upsert_operation(
            &operation_id,
            "publish",
            "sending",
            Some(&task.id),
            Some(&site.id),
            None,
            Some(&request_json),
            None,
            None,
            None,
            true,
            None,
        )?;
    }

    let create_result = service
        .adapter()
        .create_task(&site, &preview.normalized_payload);
    match create_result {
        Err(err) if err.ambiguous => {
            commit_result(service, &snap, |db| {
                db.update_outbox(&operation_id, "unknown", 1, None, None, Some(&err.message))?;
                db.upsert_operation(
                    &operation_id,
                    "publish",
                    "unknown",
                    Some(&task.id),
                    Some(&site.id),
                    None,
                    Some(&request_json),
                    None,
                    Some(&err.code),
                    Some(&err.message),
                    false,
                    Some("verify_operation"),
                )?;
                Ok(())
            })?;
            return Ok(PublishResult {
                operation_id,
                status: "unknown".into(),
                task_id: task.id,
                remote: None,
                message: "远端创建结果未确认。请先核查禅道，再绑定已有任务或确认后重试。".into(),
                next_action: Some("verify_operation".into()),
                retryable: false,
            });
        }
        Err(err) => {
            commit_result(service, &snap, |db| {
                db.update_outbox(&operation_id, "failed", 1, None, None, Some(&err.message))?;
                db.upsert_operation(
                    &operation_id,
                    "publish",
                    "failed",
                    Some(&task.id),
                    Some(&site.id),
                    None,
                    Some(&request_json),
                    None,
                    Some(&err.code),
                    Some(&err.message),
                    err.retryable,
                    None,
                )?;
                Ok(())
            })?;
            return Ok(PublishResult {
                operation_id,
                status: "failed".into(),
                task_id: task.id,
                remote: None,
                message: format!("发布失败：{}", err.message),
                next_action: None,
                retryable: err.retryable,
            });
        }
        Ok(created) => {
            // GET 核验，不能用 create 的返回值直接宣称成功。
            let verified = service.adapter().get_task(&site, &created.id);
            match verified {
                Ok(remote) => {
                    let web_url = remote.web_url.clone().or(created.web_url.clone());
                    let result_json = json!({
                        "remote_id": remote.id,
                        "web_url": web_url,
                        "raw_status": remote.status,
                    })
                    .to_string();
                    commit_result(service, &snap, |db| {
                        db.update_outbox(
                            &operation_id,
                            "succeeded",
                            1,
                            Some(&remote.id),
                            web_url.as_deref(),
                            None,
                        )?;
                        db.upsert_operation(
                            &operation_id,
                            "publish",
                            "succeeded",
                            Some(&task.id),
                            Some(&site.id),
                            Some(&remote.id),
                            Some(&request_json),
                            Some(&result_json),
                            None,
                            None,
                            false,
                            None,
                        )?;
                        db.bind_task_to_remote(&task.id, &site, &remote, "published")?;
                        Ok(())
                    })?;
                    service.notify_changed("publish");
                    Ok(PublishResult {
                        operation_id,
                        status: "succeeded".into(),
                        task_id: task.id,
                        remote: Some(RemoteRef {
                            site_id: site.id,
                            remote_id: remote.id,
                            web_url,
                        }),
                        message: "已创建并核验远端任务，编号与链接已回填。".into(),
                        next_action: None,
                        retryable: false,
                    })
                }
                Err(err) => {
                    let web_url = created.web_url.clone();
                    commit_result(service, &snap, |db| {
                        db.update_outbox(
                            &operation_id,
                            "unknown",
                            1,
                            Some(&created.id),
                            web_url.as_deref(),
                            Some(&err.message),
                        )?;
                        db.upsert_operation(
                            &operation_id,
                            "publish",
                            "unknown",
                            Some(&task.id),
                            Some(&site.id),
                            Some(&created.id),
                            Some(&request_json),
                            None,
                            Some(&err.code),
                            Some(&err.message),
                            false,
                            Some("verify_operation"),
                        )?;
                        Ok(())
                    })?;
                    service.notify_changed("publish-unknown");
                    Ok(PublishResult {
                        operation_id,
                        status: "unknown".into(),
                        task_id: task.id,
                        remote: Some(RemoteRef {
                            site_id: site.id,
                            remote_id: created.id,
                            web_url,
                        }),
                        message: format!(
                            "创建返回了编号但 GET 核验失败：{}。请先核查原操作，不要直接补发。",
                            err.message
                        ),
                        next_action: Some("verify_operation".into()),
                        retryable: false,
                    })
                }
            }
        }
    }
}

pub(crate) fn bind_remote_task_impl(
    service: &WorkManagerService,
    input: BindRemoteTaskInput,
) -> ServiceResult<BindRemoteTaskResult> {
    let (snap, site, task) = {
        let guard = service.state_lock();
        WorkManagerService::check_binding_locked(
            &guard,
            input.data_space_id.as_deref(),
            input.expected_generation,
        )?;
        let snap = guard.snapshot();
        let site = guard.db.get_site(&input.site_id)?;
        let task = guard.db.get_task(&input.task_id)?;
        if task.deleted_at.is_some() {
            return Err(ServiceError::conflict("任务已在回收站，不能绑定"));
        }
        if let Some(expected) = input.expected_revision {
            if expected != task.revision {
                return Err(ServiceError::stale_revision(format!(
                    "任务 revision 已从 {} 变为 {}，请刷新后重试",
                    expected, task.revision
                )));
            }
        }
        (snap, site, task)
    };

    // 先 GET 核验远端存在；不能凭空绑定一个编号。
    let remote = service.adapter().get_task(&site, &input.remote_id)?;

    let _ = commit_result(service, &snap, |db| {
        if let Some(link) = db.get_link_for_task(&task.id)? {
            if link.site_id != site.id || link.remote_id != input.remote_id {
                return Err(crate::error::TodoError::Conflict(format!(
                    "本地任务已绑定到另一个远端任务（{} / {}）",
                    link.site_id, link.remote_id
                )));
            }
        }
        if let Some(existing) = db.find_link(&site.id, "task", &input.remote_id)? {
            if let Some(other) = existing.local_task_id.as_deref() {
                if other != task.id {
                    return Err(crate::error::TodoError::Conflict(format!(
                        "远端任务 {} 已绑定到其他本地任务",
                        input.remote_id
                    )));
                }
            }
        }

        db.bind_task_to_remote(&task.id, &site, &remote, "bound")?;

        if let Some(operation_id) = input.operation_id.as_deref() {
            if let Some(op) = db.get_outbox(operation_id)? {
                if matches!(op.state.as_str(), "pending" | "sending" | "unknown") {
                    let payload: CreateRemoteTaskPayload = serde_json::from_str(&op.payload_json)
                        .map_err(|e| {
                        crate::error::TodoError::ValidationError(format!("发布操作内容损坏：{e}"))
                    })?;
                    if payload.name.trim() != remote.title.trim() {
                        return Err(crate::error::TodoError::Conflict(format!(
                            "远端任务标题「{}」与发布预览「{}」不一致，拒绝自动接回",
                            remote.title, payload.name
                        )));
                    }
                    let result_json = json!({
                        "remote_id": remote.id,
                        "web_url": remote.web_url,
                        "raw_status": remote.status,
                        "resolved_by": "bind_remote_task",
                    })
                    .to_string();
                    db.update_outbox(
                        operation_id,
                        "succeeded",
                        op.attempts,
                        Some(&remote.id),
                        remote.web_url.as_deref(),
                        None,
                    )?;
                    db.upsert_operation(
                        operation_id,
                        "publish",
                        "succeeded",
                        Some(&task.id),
                        Some(&site.id),
                        Some(&remote.id),
                        None,
                        Some(&result_json),
                        None,
                        None,
                        false,
                        None,
                    )?;
                }
            }
        }
        Ok(())
    })?;

    service.notify_changed("bind");
    Ok(BindRemoteTaskResult {
        task_id: task.id.clone(),
        remote: RemoteRef {
            site_id: site.id,
            remote_id: remote.id.clone(),
            web_url: remote.web_url.clone(),
        },
        raw_status: Some(remote.status.clone()),
        remote_state: remote.derive_state().as_str().to_string(),
        operation_id: input.operation_id,
    })
}

pub(crate) fn get_operation_impl(
    service: &WorkManagerService,
    id: &str,
) -> ServiceResult<Option<OperationInfo>> {
    let guard = service.state_lock();
    Ok(guard.db.get_operation(id)?)
}

pub(crate) fn list_operations_impl(
    service: &WorkManagerService,
    limit: u32,
) -> ServiceResult<Vec<OperationInfo>> {
    let guard = service.state_lock();
    Ok(guard.db.list_operations(limit)?)
}

fn commit_result<T>(
    service: &WorkManagerService,
    snap: &crate::services::DataSpaceSnapshot,
    f: impl FnOnce(&mut crate::storage::db::Database) -> std::result::Result<T, crate::error::TodoError>,
) -> ServiceResult<T> {
    service.with_original_space(snap, f)
}

fn outbox_to_result(row: &OutboxRow, db: &crate::storage::db::Database) -> PublishResult {
    let remote = row.remote_id.as_ref().map(|id| RemoteRef {
        site_id: row.site_id.clone(),
        remote_id: id.clone(),
        web_url: row.remote_web_url.clone(),
    });
    let web_url = row.remote_web_url.clone().or_else(|| {
        db.get_operation(&row.operation_id)
            .ok()
            .flatten()
            .and_then(|o| o.web_url)
    });
    let remote = remote.map(|mut r| {
        r.web_url = web_url.clone();
        r
    });
    match row.state.as_str() {
        "succeeded" => PublishResult {
            operation_id: row.operation_id.clone(),
            status: "succeeded".into(),
            task_id: row.task_id.clone(),
            remote,
            message: "该 idempotency_key 已成功发布，返回原操作。".into(),
            next_action: None,
            retryable: false,
        },
        "unknown" => PublishResult {
            operation_id: row.operation_id.clone(),
            status: "unknown".into(),
            task_id: row.task_id.clone(),
            remote,
            message: "该 idempotency_key 对应原操作结果未知，未再次补发。请先核查或绑定。".into(),
            next_action: Some("verify_operation".into()),
            retryable: false,
        },
        "failed" => PublishResult {
            operation_id: row.operation_id.clone(),
            status: "failed".into(),
            task_id: row.task_id.clone(),
            remote,
            message: row
                .last_error
                .clone()
                .unwrap_or_else(|| "该 idempotency_key 对应原操作已失败。".into()),
            next_action: None,
            retryable: true,
        },
        "resolved" => PublishResult {
            operation_id: row.operation_id.clone(),
            status: "resolved".into(),
            task_id: row.task_id.clone(),
            remote,
            message: "该 idempotency_key 对应的 unknown 操作已被人工解除；请重新预览并使用新的 key 发布。"
                .into(),
            next_action: Some("prepare_new_preview".into()),
            retryable: false,
        },
        _ => PublishResult {
            operation_id: row.operation_id.clone(),
            status: "pending".into(),
            task_id: row.task_id.clone(),
            remote,
            message: "该 idempotency_key 对应的发布操作仍在进行中。".into(),
            next_action: Some("get_operation".into()),
            retryable: false,
        },
    }
}
