//! 同步服务：完整分页扫描、远端复合身份去重、失败页不推进水位、
//! 切库在途隔离。网络调用全部在数据空间锁之外。

use std::collections::HashSet;

use chrono::{Duration, Utc};

use crate::models::integration::{
    RemoteTaskData, RemoteTaskState, SiteConfig, SyncInput, SyncOutcome, SyncScope,
};
use crate::services::{DataSpaceSnapshot, ServiceError, ServiceResult, WorkManagerService};

const SYNC_PAGE_SIZE: u32 = 100;
const MAX_PAGES: u32 = 1000;

pub(crate) fn sync_now_impl(
    service: &WorkManagerService,
    input: SyncInput,
) -> ServiceResult<SyncOutcome> {
    if service.is_syncing() {
        // 单作业：手动操作不能叠加第二个拉取；明确告知正在运行。
        return Err(
            ServiceError::new("SYNC_IN_PROGRESS", "已有同步作业正在运行，请等待完成")
                .retryable(true),
        );
    }
    service.set_syncing(true);
    let result = run_sync(service, input);
    service.set_syncing(false);
    service.refresh_sync_status();
    match result {
        Ok(outcome) => {
            service.update_sync_status(&outcome);
            Ok(outcome)
        }
        Err(err) => Err(err),
    }
}

fn run_sync(service: &WorkManagerService, input: SyncInput) -> ServiceResult<SyncOutcome> {
    let mode = input.mode.clone().unwrap_or_else(|| "full".into());
    if mode != "full" {
        // 首轮没有验证目标站点确实支持服务端修改时间过滤，不能假装增量。
        return Err(ServiceError::new(
            "CAPABILITY_MISSING",
            "尚未验证站点支持服务端修改时间过滤，当前只支持全量分页扫描（mode=full）",
        ));
    }

    let (snap, site, scope, _checkpoint) = {
        let guard = service.state_lock();
        let snap = guard.snapshot();
        let (site, scope) = resolve_site_scope(
            &guard.db,
            input.site_id.as_deref(),
            input.scope_id.as_deref(),
        )?;
        let checkpoint = guard.db.get_checkpoint(&scope.id)?;
        (snap, site, scope, checkpoint)
    };

    if !scope.enabled || !site.enabled {
        return Err(ServiceError::validation("同步范围或站点已停用"));
    }
    if scope.execution_ids.is_empty() {
        return Err(ServiceError::validation(
            "请先在集成设置中选择至少一个执行范围",
        ));
    }

    let job_id = {
        let guard = service.state_lock();
        guard
            .db
            .create_sync_job(&scope, &mode, &snap.space_id, snap.generation)?
    };

    let started_at = Utc::now().to_rfc3339();
    let mut seen: HashSet<String> = HashSet::new();
    let mut pages_done: u32 = 0;
    let mut pages_total: Option<u32> = None;
    let mut tasks_seen: u64 = 0;
    let mut tasks_created: u64 = 0;
    let mut tasks_updated: u64 = 0;
    let mut tasks_skipped: u64 = 0;
    let mut page = 1u32;
    let mut partial_reason: Option<String> = None;

    loop {
        let page_result = service
            .adapter()
            .list_my_tasks(&site, &scope, page, SYNC_PAGE_SIZE);

        match page_result {
            Err(err) => {
                // 失败页不推进整体水位：只记录错误，last_success_at 保持不变。
                let state = if pages_done > 0 { "partial" } else { "failed" };
                let last_success = {
                    let guard = service.state_lock();
                    if snapshot_matches(&guard.snapshot(), &snap) {
                        guard.db.record_sync_error(&scope.id, &err.message)?;
                        guard
                            .db
                            .finish_sync_job(&job_id, state, false, Some(&err.message))?;
                        guard
                            .db
                            .get_checkpoint(&scope.id)?
                            .and_then(|(success, _)| success)
                    } else {
                        // 切库后不再写当前库。
                        return Err(ServiceError::data_space_changed(
                            "切库后旧的同步结果被拒绝写入新数据空间",
                        ));
                    }
                };
                return Ok(build_outcome(
                    &job_id,
                    &scope,
                    &snap,
                    state,
                    pages_done,
                    pages_total,
                    tasks_seen,
                    tasks_created,
                    tasks_updated,
                    tasks_skipped,
                    false,
                    Some(err.message),
                    started_at,
                    last_success,
                ));
            }
            Ok(page_data) => {
                pages_done += 1;
                if pages_total.is_none() {
                    pages_total = page_data.total.map(|total| {
                        ((total + SYNC_PAGE_SIZE as u64 - 1) / SYNC_PAGE_SIZE as u64) as u32
                    });
                }

                let cutoff = history_cutoff(scope.history_days);
                let mut new_in_page = 0u32;
                let mut created = 0u64;
                let mut updated = 0u64;
                let mut skipped = 0u64;

                {
                    let guard = service.state_lock();
                    if !snapshot_matches(&guard.snapshot(), &snap) {
                        return Err(ServiceError::data_space_changed(
                            "切库后旧的同步结果被拒绝写入新数据空间",
                        ));
                    }
                    for remote in &page_data.items {
                        if !in_scope(remote, &scope, cutoff.as_ref()) {
                            skipped += 1;
                            continue;
                        }
                        if remote.id.trim().is_empty() {
                            skipped += 1;
                            continue;
                        }
                        tasks_seen += 1;
                        if !seen.insert(remote.id.clone()) {
                            // 分页重叠/重复页：同一远端身份只落库一次。
                            skipped += 1;
                            continue;
                        }
                        new_in_page += 1;
                        match guard.db.apply_remote_task(&site, remote)? {
                            crate::storage::integration::ImportOutcome::Created(_) => created += 1,
                            crate::storage::integration::ImportOutcome::Updated(_) => updated += 1,
                            crate::storage::integration::ImportOutcome::Skipped => skipped += 1,
                            crate::storage::integration::ImportOutcome::Hidden => skipped += 1,
                        }
                    }
                    guard.db.update_sync_job_progress(
                        &job_id,
                        pages_done,
                        pages_total,
                        tasks_seen,
                        tasks_created + created,
                        tasks_updated + updated,
                        tasks_skipped + skipped,
                    )?;
                }

                tasks_created += created;
                tasks_updated += updated;
                tasks_skipped += skipped;

                if page_data.truncated {
                    partial_reason = Some("远端标记结果被截断，未声称全量成功".into());
                    break;
                }
                if !page_data.has_more || page_data.items.is_empty() {
                    break;
                }
                if new_in_page == 0 {
                    // 远端一直返回重复页；继续会死循环，按部分成功收尾。
                    partial_reason = Some("分页返回重复数据，已停止以避免死循环".into());
                    break;
                }
                if page >= MAX_PAGES {
                    partial_reason = Some(format!("达到最大分页数 {}，结果可能不完整", MAX_PAGES));
                    break;
                }
                page += 1;
            }
        }
    }

    let complete = partial_reason.is_none();
    let state = if complete { "succeeded" } else { "partial" };

    let last_success = {
        let guard = service.state_lock();
        if !snapshot_matches(&guard.snapshot(), &snap) {
            return Err(ServiceError::data_space_changed(
                "切库后旧的同步结果被拒绝写入新数据空间",
            ));
        }
        if complete {
            guard.db.record_sync_success(&scope.id, true)?;
        } else if let Some(reason) = partial_reason.as_deref() {
            guard.db.record_sync_error(&scope.id, reason)?;
        }
        guard
            .db
            .finish_sync_job(&job_id, state, complete, partial_reason.as_deref())?;
        guard
            .db
            .get_checkpoint(&scope.id)?
            .and_then(|(success, _)| success)
    };

    if tasks_created + tasks_updated > 0 {
        service.notify_changed("sync");
    }

    Ok(build_outcome(
        &job_id,
        &scope,
        &snap,
        state,
        pages_done,
        pages_total,
        tasks_seen,
        tasks_created,
        tasks_updated,
        tasks_skipped,
        complete,
        partial_reason,
        started_at,
        last_success,
    ))
}

fn resolve_site_scope(
    db: &crate::storage::db::Database,
    site_id: Option<&str>,
    scope_id: Option<&str>,
) -> ServiceResult<(SiteConfig, SyncScope)> {
    let scope = if let Some(scope_id) = scope_id {
        db.get_scope(scope_id)?
    } else if let Some(site_id) = site_id {
        db.default_scope_for_site(site_id)?
            .ok_or_else(|| ServiceError::validation("该站点尚未配置同步范围"))?
    } else {
        db.default_scope()?
            .ok_or_else(|| ServiceError::validation("尚未配置禅道站点与同步范围"))?
    };
    let site = db.get_site(&scope.site_id)?;
    Ok((site, scope))
}

fn snapshot_matches(current: &DataSpaceSnapshot, expected: &DataSpaceSnapshot) -> bool {
    current.space_id == expected.space_id && current.generation == expected.generation
}

fn history_cutoff(history_days: i64) -> Option<chrono::DateTime<Utc>> {
    if history_days > 0 {
        Some(Utc::now() - Duration::days(history_days))
    } else {
        None
    }
}

fn in_scope(
    remote: &RemoteTaskData,
    scope: &SyncScope,
    cutoff: Option<&chrono::DateTime<Utc>>,
) -> bool {
    if !scope.execution_ids.is_empty() {
        match remote.execution_id {
            Some(id) if scope.execution_ids.contains(&id) => {}
            _ => return false,
        }
    }
    let status_filter = scope.status_filter.trim();
    if !status_filter.is_empty() && status_filter != "all" {
        let allowed: HashSet<&str> = status_filter.split(',').map(|s| s.trim()).collect();
        if !allowed.contains(remote.status.trim()) {
            return false;
        }
    }
    // 完成任务按历史窗口过滤；未完成不设创建时间下限。
    let state = remote.derive_state();
    if matches!(
        state,
        RemoteTaskState::Completed | RemoteTaskState::ClosedDone
    ) {
        if let Some(cutoff) = cutoff {
            let date = remote
                .finished_date
                .as_deref()
                .or(remote.closed_date.as_deref())
                .or(remote.last_edited_date.as_deref());
            if let Some(date) = date.and_then(|d| {
                chrono::DateTime::parse_from_rfc3339(d)
                    .ok()
                    .map(|v| v.with_timezone(&Utc))
            }) {
                if date < *cutoff {
                    return false;
                }
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn build_outcome(
    job_id: &str,
    scope: &SyncScope,
    snap: &DataSpaceSnapshot,
    state: &str,
    pages_done: u32,
    pages_total: Option<u32>,
    tasks_seen: u64,
    tasks_created: u64,
    tasks_updated: u64,
    tasks_skipped: u64,
    complete: bool,
    last_error: Option<String>,
    started_at: String,
    last_success_at: Option<String>,
) -> SyncOutcome {
    SyncOutcome {
        job_id: job_id.to_string(),
        scope_id: scope.id.clone(),
        site_id: scope.site_id.clone(),
        state: state.to_string(),
        mode: "full".into(),
        pages_done,
        pages_total,
        tasks_seen,
        tasks_created,
        tasks_updated,
        tasks_skipped,
        complete,
        last_error,
        started_at,
        finished_at: Some(Utc::now().to_rfc3339()),
        last_success_at,
        data_space_id: snap.space_id.clone(),
        generation: snap.generation,
    }
}
