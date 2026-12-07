//! 同步服务：按指定执行完整分页扫描全部状态，结合“本人相关”过滤新导入；
//! 每轮再按远端 ID 重核已映射对象，保证改指派/关闭/取消后仍持续观察。
//! 网络调用全部在数据空间锁之外；失败页不推进完整成功水位。

use std::collections::HashSet;

use chrono::{Duration, Utc};

use crate::integrations::time::{parse_remote_datetime, SiteTimeZone};
use crate::models::integration::{
    RemoteTaskData, RemoteTaskState, SiteConfig, SyncInput, SyncOutcome, SyncScope,
};
use crate::services::{DataSpaceSnapshot, ServiceError, ServiceResult, WorkManagerService};
use crate::storage::integration::{push_warning, ImportOutcome};

const SYNC_PAGE_SIZE: u32 = 100;
const MAX_PAGES: u32 = 1000;

pub(crate) fn sync_now_impl(
    service: &WorkManagerService,
    input: SyncInput,
) -> ServiceResult<SyncOutcome> {
    if !service.try_begin_sync() {
        // 单作业：手动/定时同步不能叠加第二个拉取；原子抢占失败即视为已有作业。
        return Err(
            ServiceError::new("SYNC_IN_PROGRESS", "已有同步作业正在运行，请等待完成")
                .retryable(true),
        );
    }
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
        return Err(ServiceError::new(
            "CAPABILITY_MISSING",
            "尚未验证站点支持服务端修改时间过滤，当前只支持全量分页扫描（mode=full）",
        ));
    }

    let (snap, site, scope) = {
        let guard = service.state_lock();
        WorkManagerService::check_binding_locked(
            &guard,
            input.data_space_id.as_deref(),
            input.expected_generation,
        )?;
        let snap = guard.snapshot();
        let (site, scope) = resolve_site_scope(
            &guard.db,
            input.site_id.as_deref(),
            input.scope_id.as_deref(),
        )?;
        (snap, site, scope)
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
    let mut warnings: Vec<String> = Vec::new();
    let tz = match SiteTimeZone::parse(&site.timezone) {
        Ok(tz) => tz,
        Err(e) => {
            push_warning(&mut warnings, e);
            SiteTimeZone::default_shanghai()
        }
    };
    if scope.account.trim().is_empty() {
        push_warning(
            &mut warnings,
            "同步范围未填写账号：无法证明新任务是否本人相关，本轮只更新已映射任务、不导入新任务",
        );
    }

    let cutoff = history_cutoff(scope.history_days);
    let mut seen: HashSet<String> = HashSet::new();
    let mut pages_done: u32 = 0;
    let mut pages_total_sum: Option<u32> = Some(0);
    let mut tasks_seen: u64 = 0;
    let mut tasks_created: u64 = 0;
    let mut tasks_updated: u64 = 0;
    let mut tasks_skipped: u64 = 0;
    let mut snapshot_updates: u64 = 0;
    let mut errors: Vec<String> = Vec::new();

    for execution_id in scope.execution_ids.clone() {
        let mut page = 1u32;
        let mut last_fingerprint: Option<String> = None;
        loop {
            let page_result =
                service
                    .adapter()
                    .list_execution_tasks(&site, execution_id, page, SYNC_PAGE_SIZE);

            match page_result {
                Err(err) => {
                    errors.push(format!(
                        "执行 {} 第 {} 页失败：{}",
                        execution_id, page, err.message
                    ));
                    break;
                }
                Ok(page_data) => {
                    pages_done += 1;
                    if page == 1 {
                        match page_data.total {
                            Some(total) => {
                                if let Some(sum) = pages_total_sum {
                                    let pages =
                                        (total + SYNC_PAGE_SIZE as u64 - 1) / SYNC_PAGE_SIZE as u64;
                                    pages_total_sum = Some(sum + pages as u32);
                                }
                            }
                            None => pages_total_sum = None,
                        }
                    }

                    let fingerprint = page_fingerprint(&page_data.items);
                    if page_data.has_more && last_fingerprint.as_deref() == Some(&fingerprint) {
                        errors.push(format!("执行 {} 分页返回重复数据，已停止", execution_id));
                        break;
                    }
                    last_fingerprint = Some(fingerprint);

                    if page_data.has_more && page_data.items.is_empty() {
                        errors.push(format!(
                            "执行 {} 第 {} 页为空但仍有更多页",
                            execution_id, page
                        ));
                        break;
                    }
                    if page_data.truncated {
                        errors.push(format!("执行 {} 结果被远端截断", execution_id));
                        break;
                    }

                    let mut page_created = 0u64;
                    let mut page_updated = 0u64;
                    let mut page_skipped = 0u64;
                    let mut page_snapshot = 0u64;
                    let mut page_scoped = 0u64;
                    let mut page_new = 0u64;

                    {
                        let guard = service.state_lock();
                        if !snapshot_matches(&guard.snapshot(), &snap) {
                            return Err(ServiceError::data_space_changed(
                                "切库后旧的同步结果被拒绝写入新数据空间",
                            ));
                        }
                        for remote in &page_data.items {
                            if remote.id.trim().is_empty() {
                                page_skipped += 1;
                                continue;
                            }
                            let mapped =
                                guard.db.find_link(&site.id, "task", &remote.id)?.is_some();
                            if !should_import(
                                remote,
                                &scope,
                                mapped,
                                cutoff.as_ref(),
                                &tz,
                                &mut warnings,
                            ) {
                                page_skipped += 1;
                                continue;
                            }
                            page_scoped += 1;
                            tasks_seen += 1;
                            if !seen.insert(remote.id.clone()) {
                                // 分页重叠/跨执行重复：同一远端身份只落库一次。
                                page_skipped += 1;
                                continue;
                            }
                            page_new += 1;
                            match guard.db.apply_remote_task(&site, remote, &mut warnings)? {
                                ImportOutcome::Created(_) => page_created += 1,
                                ImportOutcome::Updated(_) => page_updated += 1,
                                ImportOutcome::SnapshotOnly => page_snapshot += 1,
                                ImportOutcome::Hidden | ImportOutcome::Unchanged => {}
                            }
                        }
                        guard.db.update_sync_job_progress(
                            &job_id,
                            pages_done,
                            pages_total_sum,
                            tasks_seen,
                            tasks_created + page_created,
                            tasks_updated + page_updated,
                            tasks_skipped + page_skipped,
                            snapshot_updates + page_snapshot,
                            &warnings,
                            0,
                            0,
                        )?;
                    }

                    tasks_created += page_created;
                    tasks_updated += page_updated;
                    tasks_skipped += page_skipped;
                    snapshot_updates += page_snapshot;

                    if !page_data.has_more {
                        break;
                    }
                    if page_scoped > 0 && page_new == 0 {
                        errors.push(format!(
                            "执行 {} 第 {} 页全是已处理数据但仍有更多页，已停止",
                            execution_id, page
                        ));
                        break;
                    }
                    if page >= MAX_PAGES {
                        errors.push(format!(
                            "执行 {} 达到最大分页数 {}，结果可能不完整",
                            execution_id, MAX_PAGES
                        ));
                        break;
                    }
                    page += 1;
                }
            }
        }
    }

    // 已映射对象按远端 ID 重核：fair 轮转（last_rechecked_at 最久优先），
    // 本轮页面已观察的对象不重复 GET；超出预算的留待后续轮次。
    let budget = service.recheck_budget();
    let (candidates, total_candidates) = {
        let guard = service.state_lock();
        let total = guard.db.count_recheck_candidates(&site.id, &started_at)?;
        let candidates = guard
            .db
            .list_recheck_candidates(&site.id, &started_at, budget)?;
        (candidates, total)
    };
    let mut recheck_checked: u64 = 0;
    for (link_id, remote_id) in candidates {
        if seen.contains(&remote_id) {
            continue;
        }
        recheck_checked += 1;
        match service.adapter().get_task(&site, &remote_id) {
            Ok(remote) => {
                seen.insert(remote_id.clone());
                let mut created_here = 0u64;
                let mut updated_here = 0u64;
                let mut snapshot_here = 0u64;
                {
                    let guard = service.state_lock();
                    if !snapshot_matches(&guard.snapshot(), &snap) {
                        return Err(ServiceError::data_space_changed(
                            "切库后旧的同步结果被拒绝写入新数据空间",
                        ));
                    }
                    tasks_seen += 1;
                    match guard.db.apply_remote_task(&site, &remote, &mut warnings)? {
                        ImportOutcome::Created(_) => created_here += 1,
                        ImportOutcome::Updated(_) => updated_here += 1,
                        ImportOutcome::SnapshotOnly => snapshot_here += 1,
                        ImportOutcome::Hidden | ImportOutcome::Unchanged => {}
                    }
                    guard.db.mark_link_rechecked(&link_id)?;
                    guard.db.update_sync_job_progress(
                        &job_id,
                        pages_done,
                        pages_total_sum,
                        tasks_seen,
                        tasks_created + created_here,
                        tasks_updated + updated_here,
                        tasks_skipped,
                        snapshot_updates + snapshot_here,
                        &warnings,
                        recheck_checked,
                        0,
                    )?;
                }
                tasks_created += created_here;
                tasks_updated += updated_here;
                snapshot_updates += snapshot_here;
            }
            Err(err) => {
                let inaccessible = is_inaccessible_error(&err);
                let msg = format!(
                    "重核已映射任务 {} 失败（保留本地内容，不视作删除）：{}",
                    remote_id, err.message
                );
                push_warning(&mut warnings, msg.clone());
                {
                    let guard = service.state_lock();
                    if !snapshot_matches(&guard.snapshot(), &snap) {
                        return Err(ServiceError::data_space_changed(
                            "切库后旧的同步结果被拒绝写入新数据空间",
                        ));
                    }
                    if inaccessible {
                        guard.db.mark_link_inaccessible(&link_id, &err.message)?;
                    } else {
                        guard.db.mark_link_rechecked(&link_id)?;
                    }
                }
                // 任何重核失败都意味着完整性无法确认，不能假成功。
                errors.push(msg);
            }
        }
    }
    let recheck_pending = total_candidates.saturating_sub(recheck_checked);
    if recheck_pending > 0 {
        push_warning(
            &mut warnings,
            format!(
                "本轮重核 {}/{} 条已映射任务，剩余 {} 条将在后续轮次按最久未观察优先覆盖",
                recheck_checked, total_candidates, recheck_pending
            ),
        );
    }

    let complete = errors.is_empty();
    let state = if complete { "succeeded" } else { "partial" };
    let error_text = if errors.is_empty() {
        None
    } else {
        Some(errors.join("；"))
    };

    let last_success = {
        let guard = service.state_lock();
        if !snapshot_matches(&guard.snapshot(), &snap) {
            return Err(ServiceError::data_space_changed(
                "切库后旧的同步结果被拒绝写入新数据空间",
            ));
        }
        if complete {
            guard.db.record_sync_success(&scope.id, true)?;
        } else if let Some(reason) = error_text.as_deref() {
            guard.db.record_sync_error(&scope.id, reason)?;
        }
        guard.db.update_sync_job_progress(
            &job_id,
            pages_done,
            pages_total_sum,
            tasks_seen,
            tasks_created,
            tasks_updated,
            tasks_skipped,
            snapshot_updates,
            &warnings,
            recheck_checked,
            recheck_pending,
        )?;
        guard
            .db
            .finish_sync_job(&job_id, state, complete, error_text.as_deref())?;
        guard
            .db
            .get_checkpoint(&scope.id)?
            .and_then(|(success, _)| success)
    };

    if tasks_created + tasks_updated + snapshot_updates > 0 {
        // 终态/快照变化也要让页面刷新，不能只看本地任务是否更新。
        service.notify_changed("sync");
    }

    Ok(build_outcome(
        &job_id,
        &scope,
        &snap,
        state,
        pages_done,
        pages_total_sum,
        tasks_seen,
        tasks_created,
        tasks_updated,
        tasks_skipped,
        snapshot_updates,
        warnings,
        recheck_checked,
        recheck_pending,
        complete,
        error_text,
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

fn page_fingerprint(items: &[RemoteTaskData]) -> String {
    let mut text = String::new();
    for item in items {
        text.push_str(&item.id);
        text.push('|');
        text.push_str(&item.status);
        text.push(';');
    }
    crate::storage::integration::content_hash(&text)
}

/// 新导入是否属于“本人相关”。已映射对象一律继续观察（返回 true）。
fn should_import(
    remote: &RemoteTaskData,
    scope: &SyncScope,
    mapped: bool,
    cutoff: Option<&chrono::DateTime<Utc>>,
    tz: &SiteTimeZone,
    warnings: &mut Vec<String>,
) -> bool {
    if mapped {
        return true;
    }
    let account = scope.account.trim();
    if account.is_empty() {
        return false;
    }
    let is_mine = [
        remote.assigned_to.as_deref(),
        remote.opened_by.as_deref(),
        remote.finished_by.as_deref(),
        remote.closed_by.as_deref(),
        remote.canceled_by.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|v| v.eq_ignore_ascii_case(account));
    if !is_mine {
        return false;
    }

    let status_filter = scope.status_filter.trim();
    if !status_filter.is_empty() && status_filter != "all" {
        let allowed: HashSet<&str> = status_filter.split(',').map(|s| s.trim()).collect();
        if !allowed.contains(remote.status.trim()) {
            return false;
        }
    }

    let state = remote.derive_state();
    if matches!(
        state,
        RemoteTaskState::Completed | RemoteTaskState::ClosedDone
    ) {
        if let Some(cutoff) = cutoff {
            let raw = remote
                .finished_date
                .as_deref()
                .or(remote.closed_date.as_deref())
                .or(remote.last_edited_date.as_deref());
            if let Some(raw) = raw {
                let parsed = parse_remote_datetime(Some(raw), tz);
                if let Some(w) = parsed.warning {
                    // 解析失败时明确告警，并保留导入，避免静默扩大或缩小过滤。
                    push_warning(
                        warnings,
                        format!(
                            "任务 {} 历史窗口时间无法解析：{}（已保留导入）",
                            remote.id, w
                        ),
                    );
                }
                if let Some(dt) = parsed.utc {
                    if dt < *cutoff {
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn is_inaccessible_error(err: &crate::integrations::AdapterError) -> bool {
    let code = err.code.to_ascii_uppercase();
    let msg = err.message.to_ascii_lowercase();
    let permissionish = msg.contains("403")
        || msg.contains("404")
        || msg.contains("forbidden")
        || msg.contains("not found")
        || msg.contains("unauthorized")
        || msg.contains("无权限")
        || msg.contains("不存在");
    matches!(
        code.as_str(),
        "REMOTE_NOT_FOUND" | "FORBIDDEN" | "UNAUTHORIZED" | "AUTH_REQUIRED"
    ) || ((code == "REMOTE_ERROR" || code == "CLI_EXIT") && permissionish)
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
    snapshot_updates: u64,
    warnings: Vec<String>,
    recheck_checked: u64,
    recheck_pending: u64,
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
        snapshot_updates,
        warnings,
        recheck_checked,
        recheck_pending,
        complete,
        last_error,
        started_at,
        finished_at: Some(Utc::now().to_rfc3339()),
        last_success_at,
        data_space_id: snap.space_id.clone(),
        generation: snap.generation,
    }
}
