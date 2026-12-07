//! 领域服务定向复测：临时独立库 + fake 适配器，不接触 dev 默认库或用户数据。

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::json;
use todo_core::integrations::fake::{remote_task, FakeAdapter, FakeCreateMode, FakePage};
use todo_core::models::integration::{
    BindRemoteTaskInput, IntegrationSiteInput, PreparePublishInput, PublishFields, PublishInput,
    RemoteTaskData, ResolveUnknownOperationInput, SyncInput,
};
use todo_core::models::task::{TaskQuery, TaskUpdateInput};
use todo_core::{WorkManagerService, ZenTaoAdapter};

fn temp_db(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wm-core-test-{}-{}", tag, uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("tasks.db")
}

fn cleanup(path: &PathBuf) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }
}

fn service_with(
    adapter: FakeAdapter,
    tag: &str,
) -> (Arc<WorkManagerService>, Arc<FakeAdapter>, PathBuf) {
    let adapter = Arc::new(adapter);
    let db = temp_db(tag);
    let service =
        Arc::new(WorkManagerService::open(&db, adapter.clone() as Arc<dyn ZenTaoAdapter>).unwrap());
    (service, adapter, db)
}

fn configure_site(service: &WorkManagerService) -> String {
    let site = service
        .create_site(IntegrationSiteInput {
            timezone: None,
            name: "fake".into(),
            base_url: "http://fake.local".into(),
            profile_ref: Some("default".into()),
            account: Some("alice".into()),
            display_name: Some("Alice".into()),
            execution_ids: vec![1],
            history_days: Some(0),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .unwrap();
    site.id
}

fn all_tasks(service: &WorkManagerService) -> Vec<todo_core::Task> {
    service
        .list_tasks(TaskQuery {
            page: Some(1),
            page_size: Some(200),
            ..Default::default()
        })
        .unwrap()
        .items
}

#[test]
fn pagination_dedupes_and_failed_page_does_not_advance_watermark() {
    let page1 = FakePage {
        items: vec![remote_task("1", "wait"), remote_task("2", "doing")],
        total: Some(4),
        has_more: true,
    };
    let page2 = FakePage {
        items: vec![remote_task("2", "doing"), remote_task("3", "done")],
        total: Some(4),
        has_more: true,
    };
    let page3 = FakePage {
        items: vec![remote_task("4", "wait")],
        total: Some(4),
        has_more: false,
    };
    let adapter = FakeAdapter::new(vec![page1, page2, page3]);
    adapter.set_fail_page(2, true);
    let (service, adapter, db) = service_with(adapter, "pagination");
    let site_id = configure_site(&service);

    // 第 2 页失败：第 1 页已落库，但整体水位不能推进。
    let outcome = service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site_id.clone()),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();
    assert_eq!(outcome.state, "partial");
    assert!(!outcome.complete);
    assert_eq!(outcome.pages_done, 1);
    assert!(outcome.last_error.is_some());
    assert_eq!(all_tasks(&service).len(), 2);
    assert!(
        service.sync_status().last_success_at.is_none(),
        "失败页不能推进 last_success 水位"
    );

    // 恢复后再次全量：去重（第 2 页重复了 id=2），不重复创建。
    adapter.set_fail_page(2, false);
    let outcome = service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site_id),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();
    assert_eq!(outcome.state, "succeeded");
    assert!(outcome.complete);
    assert_eq!(outcome.pages_done, 3);
    assert_eq!(outcome.tasks_seen, 5, "重复页仍计入 observed，但只落库一次");
    assert_eq!(outcome.tasks_created, 2, "第二轮的 3/4 各创建一次");
    assert_eq!(
        outcome.tasks_updated, 0,
        "远端快照未变化的已映射任务不应递增 revision 或重复计数"
    );
    assert_eq!(outcome.snapshot_updates, 0);
    assert_eq!(all_tasks(&service).len(), 4);
    assert!(service.sync_status().last_success_at.is_some());
    let last = service
        .sync_status()
        .last_outcome
        .expect("最近一次同步结果");
    assert_eq!(last.state, "succeeded");
    assert!(last.complete);

    cleanup(&db);
}

#[test]
fn repeated_page_terminates_without_infinite_loop() {
    let page1 = FakePage {
        items: vec![remote_task("1", "wait"), remote_task("2", "wait")],
        total: Some(99),
        has_more: true,
    };
    let adapter = FakeAdapter::new(vec![page1]);
    adapter.set_duplicate_page(1, 2);
    let (service, _adapter, db) = service_with(adapter, "duplicate");
    let site_id = configure_site(&service);

    let outcome = service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site_id),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();
    assert_eq!(outcome.state, "partial");
    assert!(outcome.last_error.unwrap().contains("重复"));
    assert_eq!(all_tasks(&service).len(), 2);

    cleanup(&db);
}

#[test]
fn status_and_remote_times_are_preserved_without_counting_cancel_as_done() {
    let mut done = remote_task("10", "done");
    done.real_started = Some("2024-01-01T00:00:00Z".into());
    done.finished_date = Some("2024-01-02T00:00:00Z".into());
    done.description = Some("远端正文".into());

    let paused = remote_task("11", "pause");
    let cancelled = remote_task("12", "cancel");

    let mut closed_done = remote_task("13", "closed");
    closed_done.closed_reason = Some("done".into());
    closed_done.finished_date = Some("2024-01-03T00:00:00Z".into());

    let mut closed_cancel = remote_task("14", "closed");
    closed_cancel.closed_reason = Some("cancel".into());

    let page = FakePage {
        items: vec![done, paused, cancelled, closed_done, closed_cancel],
        total: Some(5),
        has_more: false,
    };
    let adapter = FakeAdapter::new(vec![page]);
    let (service, _adapter, db) = service_with(adapter, "status");
    let site_id = configure_site(&service);
    service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site_id.clone()),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();

    let tasks = all_tasks(&service);
    // done + pause + closed(done) 三个投影为本地任务；cancel/closed(cancel) 不导入。
    assert_eq!(tasks.len(), 3);

    let done_task = tasks
        .iter()
        .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some("10"))
        .expect("done 任务");
    assert_eq!(done_task.status, todo_core::TaskStatus::Completed);
    assert_eq!(
        done_task.started_at.as_deref(),
        Some("2024-01-01T00:00:00Z")
    );
    assert_eq!(
        done_task.completed_at.as_deref(),
        Some("2024-01-02T00:00:00Z")
    );
    assert_eq!(done_task.time_spent, Some(1440));
    assert_ne!(
        done_task.completed_at.as_deref(),
        Some(chrono::Utc::now().to_rfc3339().as_str()),
        "不能用同步时刻当历史完成时间"
    );

    let paused_task = tasks
        .iter()
        .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some("11"))
        .expect("pause 任务");
    assert_eq!(paused_task.status, todo_core::TaskStatus::InProgress);
    assert!(paused_task.completed_at.is_none());

    let closed_done_task = tasks
        .iter()
        .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some("13"))
        .expect("closed done 任务");
    assert_eq!(closed_done_task.status, todo_core::TaskStatus::Completed);

    // 取消/未知终结不进入本地完成统计。
    let stats = service.get_task_stats().unwrap();
    assert_eq!(stats.completed, 2, "done + closed(done)，不含 cancel");

    // 个人备注与远端正文分开：同步不会覆盖个人备注。
    service
        .update_task(
            &done_task.id,
            TaskUpdateInput {
                personal_note: Some(Some("我的个人备注".into())),
                ..Default::default()
            },
        )
        .unwrap();
    service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site_id),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();
    let after = service.get_task_full(&done_task.id).unwrap();
    assert_eq!(after.personal_note.as_deref(), Some("我的个人备注"));
    assert_eq!(after.description.as_deref(), Some("远端正文"));

    cleanup(&db);
}

#[test]
fn switching_database_rejects_inflight_sync_without_writing_new_space() {
    let page = FakePage {
        items: vec![remote_task("100", "wait")],
        total: Some(1),
        has_more: false,
    };
    let adapter = FakeAdapter::new(vec![page]);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    adapter.set_list_hook(Arc::new(move |page: u32| {
        if page == 1 {
            let _ = started_tx.send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
    }));

    let (service, _adapter, old_db) = service_with(adapter, "switch-old");
    let site_id = configure_site(&service);

    let sync_service = service.clone();
    let handle = thread::spawn(move || {
        sync_service.sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site_id),
            scope_id: None,
            mode: Some("full".into()),
        })
    });

    // 等同步在“网络”调用中挂起，然后切库，再放行。
    started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let new_db = temp_db("switch-new");
    service.switch_db(&new_db).unwrap();
    release_tx.send(()).unwrap();

    let result = handle.join().unwrap();
    let err = result.expect_err("切库后旧请求必须被拒绝");
    assert_eq!(err.code, "DATA_SPACE_CHANGED");

    // 新库完全没有被旧请求写入。
    assert_eq!(all_tasks(&service).len(), 0);
    let old_direct = todo_core::Database::new(&old_db).unwrap();
    let old_page = old_direct
        .list_tasks(TaskQuery {
            page: Some(1),
            page_size: Some(200),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(old_page.items.len(), 0, "放行前已切库，旧库也不应写入该页");

    cleanup(&old_db);
    cleanup(&new_db);
}

#[test]
fn duplicate_publish_and_unknown_do_not_resend() {
    let adapter = FakeAdapter::new(vec![]);
    let (service, adapter, db) = service_with(adapter, "publish");
    let site_id = configure_site(&service);

    let task = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "写发布测试".into(),
                project_id: None,
                description: Some("本地草稿".into()),
                priority: Some(2),
                parent_id: None,
            },
            None,
        )
        .unwrap();

    let preview = service
        .prepare_publish(PreparePublishInput {
            task_id: task.id.clone(),
            site_id: site_id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                assigned_to: Some("alice".into()),
                ..Default::default()
            },
            expected_revision: Some(task.revision),
        })
        .unwrap();
    assert!(preview.missing_fields.is_empty());

    let first = service
        .publish_task(PublishInput {
            expected_generation: None,
            preview_id: preview.preview_id.clone(),
            preview_hash: preview.preview_hash.clone(),
            idempotency_key: "publish-key-1".into(),
            data_space_id: None,
        })
        .unwrap();
    assert_eq!(first.status, "succeeded");
    assert_eq!(adapter.create_calls(), 1);

    // 同 key 重放：返回原 operation，不再调用 create。
    let replay = service
        .publish_task(PublishInput {
            expected_generation: None,
            preview_id: preview.preview_id.clone(),
            preview_hash: preview.preview_hash.clone(),
            idempotency_key: "publish-key-1".into(),
            data_space_id: None,
        })
        .unwrap();
    assert_eq!(replay.status, "succeeded");
    assert_eq!(replay.operation_id, first.operation_id);
    assert_eq!(adapter.create_calls(), 1, "同 idempotency_key 不能补发");

    // unknown：超时后重试同 key 仍然不补发。
    adapter.set_create_mode(FakeCreateMode::Ambiguous);
    let task2 = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "unknown 发布".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
            },
            None,
        )
        .unwrap();
    let preview2 = service
        .prepare_publish(PreparePublishInput {
            task_id: task2.id.clone(),
            site_id: site_id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                ..Default::default()
            },
            expected_revision: Some(task2.revision),
        })
        .unwrap();
    let unknown = service
        .publish_task(PublishInput {
            expected_generation: None,
            preview_id: preview2.preview_id.clone(),
            preview_hash: preview2.preview_hash.clone(),
            idempotency_key: "publish-key-2".into(),
            data_space_id: None,
        })
        .unwrap();
    assert_eq!(unknown.status, "unknown");
    assert_eq!(unknown.next_action.as_deref(), Some("verify_operation"));
    assert_eq!(adapter.create_calls(), 2);

    let retry = service
        .publish_task(PublishInput {
            expected_generation: None,
            preview_id: preview2.preview_id.clone(),
            preview_hash: preview2.preview_hash.clone(),
            idempotency_key: "publish-key-2".into(),
            data_space_id: None,
        })
        .unwrap();
    assert_eq!(retry.status, "unknown");
    assert_eq!(adapter.create_calls(), 2, "unknown 重试不能盲目补发");

    // 先核查/绑定已有远端任务，才能把 unknown 接回。
    let mut remote = remote_task("777", "wait");
    remote.title = task2.title.clone();
    adapter.insert_remote_task(remote);
    let bound = service
        .bind_remote_task(BindRemoteTaskInput {
            data_space_id: None,
            expected_generation: None,
            task_id: task2.id.clone(),
            site_id: site_id.clone(),
            remote_id: "777".into(),
            expected_revision: Some(task2.revision),
            operation_id: Some(unknown.operation_id.clone()),
        })
        .unwrap();
    assert_eq!(bound.remote.remote_id, "777");
    let op = service
        .get_operation(&unknown.operation_id)
        .unwrap()
        .expect("operation");
    assert_eq!(op.status, "succeeded");

    // 同 key 不同 payload：IDEMPOTENCY_CONFLICT，不新建第二个 operation。
    let task3 = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "冲突测试".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
            },
            None,
        )
        .unwrap();
    let preview3 = service
        .prepare_publish(PreparePublishInput {
            task_id: task3.id.clone(),
            site_id: site_id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                ..Default::default()
            },
            expected_revision: Some(task3.revision),
        })
        .unwrap();
    let conflict = service.publish_task(PublishInput {
        expected_generation: None,
        preview_id: preview3.preview_id.clone(),
        preview_hash: preview3.preview_hash.clone(),
        idempotency_key: "publish-key-1".into(),
        data_space_id: None,
    });
    assert_eq!(conflict.unwrap_err().code, "IDEMPOTENCY_CONFLICT");

    cleanup(&db);
}

#[test]
fn sync_scope_filters_execution_and_history() {
    let mut in_scope = remote_task("21", "wait");
    in_scope.execution_id = Some(1);
    let mut other_execution = remote_task("22", "wait");
    other_execution.execution_id = Some(2);
    let mut old_done = remote_task("23", "done");
    old_done.execution_id = Some(1);
    old_done.finished_date = Some("2020-01-01T00:00:00Z".into());

    let page = FakePage {
        items: vec![in_scope, other_execution, old_done],
        total: Some(3),
        has_more: false,
    };
    let adapter = FakeAdapter::new(vec![page]);
    let (service, _adapter, db) = service_with(adapter, "scope");
    let site = service
        .create_site(IntegrationSiteInput {
            timezone: None,
            name: "fake".into(),
            base_url: "http://fake.local".into(),
            profile_ref: None,
            account: Some("alice".into()),
            display_name: None,
            execution_ids: vec![1],
            history_days: Some(90),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .unwrap();
    let outcome = service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site.id),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();
    assert_eq!(outcome.state, "succeeded");
    assert_eq!(outcome.tasks_created, 1, "只导入指定执行且历史窗口内的任务");
    assert_eq!(all_tasks(&service).len(), 1);
    cleanup(&db);
}

// 防止未使用导入告警：该测试文件也用到了 json 宏做可读性断言。
#[test]
fn remote_mapping_shape_is_stable() {
    let _ = json!({"status": "wait"});
    let state = RemoteTaskData {
        status: "closed".into(),
        closed_reason: Some("cancel".into()),
        ..Default::default()
    }
    .derive_state();
    assert_eq!(state.as_str(), "closed_cancel");
}

#[test]
fn local_delete_and_purge_are_not_revived_by_sync() {
    let page = FakePage {
        items: vec![remote_task("30", "wait")],
        total: Some(1),
        has_more: false,
    };
    let adapter = FakeAdapter::new(vec![page]);
    let (service, _adapter, db) = service_with(adapter, "hidden");
    let site_id = configure_site(&service);

    let sync = || {
        service
            .sync_now(SyncInput {
                data_space_id: None,
                expected_generation: None,
                site_id: Some(site_id.clone()),
                scope_id: None,
                mode: Some("full".into()),
            })
            .unwrap()
    };

    sync();
    let tasks = all_tasks(&service);
    assert_eq!(tasks.len(), 1);
    let task_id = tasks[0].id.clone();

    // 本地软删除后，下一轮同步不能复活它。
    service.delete_task(&task_id).unwrap();
    assert_eq!(all_tasks(&service).len(), 0);
    sync();
    assert_eq!(all_tasks(&service).len(), 0, "软删除任务不被拉回复活");
    assert!(
        service
            .get_task_full(&task_id)
            .unwrap()
            .deleted_at
            .is_some(),
        "软删除时间应保留"
    );

    // 永久清理后，链接保持 ignored，后续同步也不再创建同名任务。
    service.purge_task(&task_id).unwrap();
    assert!(service.get_task_full(&task_id).is_err());
    let after_purge = sync();
    assert_eq!(all_tasks(&service).len(), 0, "永久清理后不复活");
    assert_eq!(
        after_purge.tasks_created, 0,
        "ignored 的远端身份不应重新建任务"
    );
    assert_eq!(
        after_purge.snapshot_updates, 0,
        "tombstone 不产生可见快照刷新"
    );

    cleanup(&db);
}

#[test]
fn only_one_sync_job_can_run_at_a_time() {
    let page = FakePage {
        items: vec![remote_task("40", "wait")],
        total: Some(1),
        has_more: false,
    };
    let adapter = FakeAdapter::new(vec![page]);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    adapter.set_list_hook(Arc::new(move |page: u32| {
        if page == 1 {
            let _ = started_tx.send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
    }));

    let (service, _adapter, db) = service_with(adapter, "single-job");
    let site_id = configure_site(&service);

    let first_service = service.clone();
    let first_site = site_id.clone();
    let first = thread::spawn(move || {
        first_service.sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(first_site),
            scope_id: None,
            mode: Some("full".into()),
        })
    });

    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一个同步应开始");
    let second = service.sync_now(SyncInput {
        data_space_id: None,
        expected_generation: None,
        site_id: Some(site_id),
        scope_id: None,
        mode: Some("full".into()),
    });
    assert_eq!(second.unwrap_err().code, "SYNC_IN_PROGRESS");

    release_tx.send(()).unwrap();
    let first = first.join().unwrap().expect("第一个同步应完成");
    assert_eq!(first.state, "succeeded");

    cleanup(&db);
}

#[test]
fn mapped_tasks_keep_final_states_after_reassignment_and_closing() {
    let mut t50 = remote_task("50", "doing");
    t50.execution_id = Some(1);
    let mut t51 = remote_task("51", "doing");
    t51.execution_id = Some(1);
    let page = FakePage {
        items: vec![t50.clone(), t51.clone()],
        total: Some(2),
        has_more: false,
    };
    let adapter = FakeAdapter::new(vec![page]);
    adapter.insert_remote_task(t50);
    adapter.insert_remote_task(t51);
    let (service, adapter, db) = service_with(adapter, "final-state");
    let site_id = configure_site(&service);
    let sync = || {
        service
            .sync_now(SyncInput {
                data_space_id: None,
                expected_generation: None,
                site_id: Some(site_id.clone()),
                scope_id: None,
                mode: Some("full".into()),
            })
            .unwrap()
    };
    sync();
    assert_eq!(all_tasks(&service).len(), 2);

    // 他人完成 / 取消并把 assignedTo 改走：已映射任务仍必须更新到终态。
    let mut done_by_other = remote_task("50", "closed");
    done_by_other.execution_id = Some(1);
    done_by_other.assigned_to = Some("bob".into());
    done_by_other.closed_reason = Some("done".into());
    done_by_other.finished_date = Some("2026-01-02 10:00:00".into());
    let mut cancel_by_other = remote_task("51", "cancel");
    cancel_by_other.execution_id = Some(1);
    cancel_by_other.assigned_to = Some("bob".into());
    adapter.set_pages(vec![FakePage {
        items: vec![done_by_other.clone(), cancel_by_other.clone()],
        total: Some(2),
        has_more: false,
    }]);
    adapter.insert_remote_task(done_by_other);
    adapter.insert_remote_task(cancel_by_other.clone());
    let outcome = sync();
    assert!(outcome.snapshot_updates >= 1);

    let tasks = all_tasks(&service);
    let task50 = tasks
        .iter()
        .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some("50"))
        .unwrap();
    assert_eq!(
        task50.status,
        todo_core::TaskStatus::Completed,
        "他人关闭为 done 仍应同步为完成"
    );
    let task51 = tasks
        .iter()
        .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some("51"))
        .unwrap();
    assert_eq!(
        task51.status,
        todo_core::TaskStatus::InProgress,
        "他人取消不能混成完成"
    );
    assert_eq!(task51.remote.as_ref().unwrap().remote_state, "cancelled");

    // 任务被移出所选执行后，仍按远端 ID 重核并更新终态。
    let mut t52 = remote_task("52", "doing");
    t52.execution_id = Some(1);
    adapter.set_pages(vec![FakePage {
        items: vec![t52.clone()],
        total: Some(1),
        has_more: false,
    }]);
    adapter.insert_remote_task(t52);
    sync();
    let task52_id = all_tasks(&service)
        .into_iter()
        .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some("52"))
        .unwrap()
        .id;

    let mut done_outside = remote_task("52", "done");
    done_outside.execution_id = Some(2); // 移出执行 1
    done_outside.assigned_to = Some("bob".into());
    done_outside.finished_date = Some("2026-01-03 10:00:00".into());
    adapter.set_pages(vec![FakePage {
        items: vec![],
        total: Some(0),
        has_more: false,
    }]);
    adapter.insert_remote_task(done_outside);
    sync();
    let task52 = service.get_task_full(&task52_id).unwrap();
    assert_eq!(task52.status, todo_core::TaskStatus::Completed);
    assert_eq!(
        all_tasks(&service).len(),
        3,
        "不能因为列表消失而删除本地任务"
    );

    cleanup(&db);
}

#[test]
fn remote_dates_are_normalized_with_site_timezone_and_history_filter() {
    let mut t1 = remote_task("60", "done");
    t1.execution_id = Some(1);
    t1.real_started = Some("2026-11-30 23:30:00".into());
    t1.finished_date = Some("2026-12-01 00:30:00".into());
    let mut t2 = remote_task("61", "done");
    t2.execution_id = Some(1);
    t2.real_started = Some("2026-11-30 22:00:00".into());
    t2.finished_date = Some("2026-12-01".into());
    let mut t3 = remote_task("62", "done");
    t3.execution_id = Some(1);
    t3.finished_date = Some("不是日期".into());
    let mut old = remote_task("63", "done");
    old.execution_id = Some(1);
    old.finished_date = Some("2020-01-01 00:00:00".into());

    let adapter = FakeAdapter::new(vec![FakePage {
        items: vec![t1, t2, t3, old],
        total: Some(4),
        has_more: false,
    }]);
    let (service, _adapter, db) = service_with(adapter, "timezone");
    let site = service
        .create_site(IntegrationSiteInput {
            timezone: Some("Asia/Shanghai".into()),
            name: "fake".into(),
            base_url: "http://fake.local".into(),
            profile_ref: None,
            account: Some("alice".into()),
            display_name: None,
            execution_ids: vec![1],
            history_days: Some(90),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .unwrap();
    let outcome = service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site.id),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap();

    assert_eq!(outcome.tasks_created, 3, "90 天外的完成任务应被过滤");
    assert!(
        outcome.warnings.iter().any(|w| w.contains("无法解析")),
        "非法日期必须有明确警告：{:?}",
        outcome.warnings
    );

    let tasks = all_tasks(&service);
    let find = |id: &str| {
        tasks
            .iter()
            .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some(id))
            .unwrap()
    };
    let t1 = find("60");
    assert_eq!(t1.started_at.as_deref(), Some("2026-11-30T15:30:00Z"));
    assert_eq!(t1.completed_at.as_deref(), Some("2026-11-30T16:30:00Z"));
    assert_eq!(t1.time_spent, Some(60), "跨午夜按 UTC 计算耗时");
    let t2 = find("61");
    assert_eq!(t2.completed_at.as_deref(), Some("2026-11-30T16:00:00Z"));
    let t3 = find("62");
    assert!(t3.completed_at.is_none(), "非法完成时间不能补成同步时刻");
    assert_eq!(t3.time_spent, None);

    cleanup(&db);
}

#[test]
fn unknown_operation_can_be_resolved_then_republished_with_audit_chain() {
    let adapter = FakeAdapter::new(vec![]);
    let (service, adapter, db) = service_with(adapter, "resolve-unknown");
    let site_id = configure_site(&service);
    let (space_id, generation) = service.space_identity();

    let task = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "unknown 解除".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
            },
            None,
        )
        .unwrap();
    let preview = service
        .prepare_publish(PreparePublishInput {
            task_id: task.id.clone(),
            site_id: site_id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                ..Default::default()
            },
            expected_revision: Some(task.revision),
        })
        .unwrap();

    adapter.set_create_mode(FakeCreateMode::Ambiguous);
    let unknown = service
        .publish_task(PublishInput {
            preview_id: preview.preview_id.clone(),
            preview_hash: preview.preview_hash.clone(),
            idempotency_key: "unknown-k1".into(),
            data_space_id: None,
            expected_generation: None,
        })
        .unwrap();
    assert_eq!(unknown.status, "unknown");

    // 换 key 也不能绕过尚未解除的 unknown。
    let bypass = service.publish_task(PublishInput {
        preview_id: preview.preview_id.clone(),
        preview_hash: preview.preview_hash.clone(),
        idempotency_key: "unknown-k2".into(),
        data_space_id: None,
        expected_generation: None,
    });
    assert_eq!(bypass.unwrap_err().code, "CONFLICT");

    let base = ResolveUnknownOperationInput {
        operation_id: unknown.operation_id.clone(),
        data_space_id: Some(space_id.clone()),
        expected_generation: Some(generation),
        expected_revision: Some(task.revision),
        confirmed_not_created: false,
        reason: String::new(),
        actor: Some("test".into()),
    };
    let not_confirmed = service.resolve_unknown_operation(base.clone());
    assert_eq!(not_confirmed.unwrap_err().code, "VALIDATION_ERROR");

    let mut input = base;
    input.confirmed_not_created = true;
    input.reason = "已到禅道核查，确认未创建".into();
    let resolved = service.resolve_unknown_operation(input.clone()).unwrap();
    assert_eq!(resolved.status, "resolved");
    assert!(resolved.operation.resolved_at.is_some());
    assert_eq!(resolved.operation.resolved_by.as_deref(), Some("test"));

    let again = service.resolve_unknown_operation(input).unwrap();
    assert_eq!(again.status, "resolved");

    adapter.set_create_mode(FakeCreateMode::Success);
    let current_revision = service.get_task_full(&task.id).unwrap().revision;
    let preview2 = service
        .prepare_publish(PreparePublishInput {
            task_id: task.id.clone(),
            site_id: site_id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                ..Default::default()
            },
            expected_revision: Some(current_revision),
        })
        .unwrap();
    let republished = service
        .publish_task(PublishInput {
            preview_id: preview2.preview_id,
            preview_hash: preview2.preview_hash,
            idempotency_key: "unknown-k3".into(),
            data_space_id: None,
            expected_generation: None,
        })
        .unwrap();
    assert_eq!(republished.status, "succeeded");
    let new_op = service
        .get_operation(&republished.operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        new_op.supersedes_operation_id.as_deref(),
        Some(unknown.operation_id.as_str())
    );

    // 重启持久性：重新打开同一库，resolved 状态仍在。
    drop(service);
    let adapter2 = Arc::new(FakeAdapter::new(vec![]));
    let service2 =
        WorkManagerService::open(&db, adapter2.clone() as Arc<dyn ZenTaoAdapter>).unwrap();
    let op = service2
        .get_operation(&unknown.operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(op.status, "resolved");
    assert_eq!(
        op.resolution_reason.as_deref(),
        Some("已到禅道核查，确认未创建")
    );

    let resolve_succeeded = service2.resolve_unknown_operation(ResolveUnknownOperationInput {
        operation_id: republished.operation_id,
        data_space_id: Some(service2.space_identity().0),
        expected_generation: Some(service2.space_identity().1),
        expected_revision: None,
        confirmed_not_created: true,
        reason: "不应成功".into(),
        actor: Some("test".into()),
    });
    assert_eq!(
        resolve_succeeded.unwrap_err().code,
        "CONFLICT",
        "succeeded 操作不能解除"
    );

    cleanup(&db);
}

fn copy_db_with_sidecars(src: &PathBuf, dst: &PathBuf) {
    for suffix in ["", "-wal", "-shm"] {
        let from = PathBuf::from(format!("{}{}", src.to_string_lossy(), suffix));
        let to = PathBuf::from(format!("{}{}", dst.to_string_lossy(), suffix));
        if from.exists() {
            std::fs::copy(&from, &to).unwrap();
        }
    }
}

#[test]
fn clone_database_identity_is_detected_and_requires_explicit_reset() {
    let dir = std::env::temp_dir().join(format!("wm-clone-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db1 = dir.join("a.db");
    let db2 = dir.join("b.db");
    let registry = dir.join("space-registry.json");
    let adapter = Arc::new(FakeAdapter::new(vec![])) as Arc<dyn ZenTaoAdapter>;

    let service =
        WorkManagerService::open_with_registry(&db1, adapter.clone(), Some(registry.clone()))
            .unwrap();
    let original_space = service.space_identity().0;
    drop(service);
    copy_db_with_sidecars(&db1, &db2);

    let service =
        WorkManagerService::open_with_registry(&db1, adapter.clone(), Some(registry.clone()))
            .unwrap();
    let err = service
        .switch_db_with_options(&db2, false)
        .expect_err("克隆库必须被拒绝");
    assert_eq!(err.code, "CLONE_DATA_SPACE");

    let switched = service.switch_db_with_options(&db2, true).unwrap();
    assert_ne!(switched.space_id, original_space, "显式动作应生成新身份");
    let original = todo_core::Database::new(&db1).unwrap();
    assert_eq!(
        original.data_space_id().unwrap(),
        original_space,
        "原库身份不能被自动修改"
    );

    // 以克隆库启动：能识别并提示；用户确认后可生成新身份。
    let db3 = dir.join("c.db");
    copy_db_with_sidecars(&db1, &db3);
    let service3 =
        WorkManagerService::open_with_registry(&db3, adapter, Some(registry.clone())).unwrap();
    assert!(service3.clone_warning().is_some(), "启动时应识别克隆库");
    let new_identity = service3.regenerate_current_space_identity().unwrap();
    assert_ne!(new_identity.space_id, original_space);
    assert!(service3.clone_warning().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn write_binding_generation_survives_switching_back_to_same_space() {
    let adapter = FakeAdapter::new(vec![]);
    let (service, _adapter, db1) = service_with(adapter, "binding-old");
    let (space, generation) = service.space_identity();

    let db2 = temp_db("binding-new");
    service.switch_db(&db2).unwrap();
    service.switch_db(&db1).unwrap();
    let (space_after, generation_after) = service.space_identity();
    assert_eq!(space_after, space, "切回同一文件时 space_id 相同");
    assert!(generation_after > generation, "generation 必须继续递增");

    let err = service
        .require_write_binding(Some(&space), Some(generation))
        .unwrap_err();
    assert_eq!(err.code, "DATA_SPACE_CHANGED");

    let missing = service.require_write_binding(None, None).unwrap_err();
    assert_eq!(missing.code, "DATA_SPACE_BINDING_REQUIRED");

    let create_err = service
        .create_task_checked(
            todo_core::CreateTaskInput {
                title: "旧 generation 不应创建".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
            },
            None,
            Some(&space),
            Some(generation),
        )
        .unwrap_err();
    assert_eq!(create_err.code, "DATA_SPACE_CHANGED");

    let sync_err = service
        .sync_now(SyncInput {
            site_id: None,
            scope_id: None,
            mode: Some("full".into()),
            data_space_id: Some(space.clone()),
            expected_generation: Some(generation),
        })
        .unwrap_err();
    assert_eq!(sync_err.code, "DATA_SPACE_CHANGED");

    let publish_err = service
        .publish_task(PublishInput {
            preview_id: "p".into(),
            preview_hash: "h".into(),
            idempotency_key: "k".into(),
            data_space_id: Some(space.clone()),
            expected_generation: Some(generation),
        })
        .unwrap_err();
    assert_eq!(publish_err.code, "DATA_SPACE_CHANGED");

    let resolve_err = service
        .resolve_unknown_operation(ResolveUnknownOperationInput {
            operation_id: "o".into(),
            data_space_id: Some(space),
            expected_generation: Some(generation),
            expected_revision: None,
            confirmed_not_created: true,
            reason: "旧 generation".into(),
            actor: Some("test".into()),
        })
        .unwrap_err();
    assert_eq!(resolve_err.code, "DATA_SPACE_CHANGED");

    cleanup(&db1);
    cleanup(&db2);
}

#[test]
fn concurrent_publish_with_same_key_creates_one_operation() {
    let adapter = FakeAdapter::new(vec![]);
    let (service, adapter, db) = service_with(adapter, "concurrent-publish");
    let site_id = configure_site(&service);
    let task = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "并发发布".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
            },
            None,
        )
        .unwrap();
    let preview = service
        .prepare_publish(PreparePublishInput {
            task_id: task.id,
            site_id,
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                ..Default::default()
            },
            expected_revision: Some(task.revision),
        })
        .unwrap();

    let input = PublishInput {
        preview_id: preview.preview_id,
        preview_hash: preview.preview_hash,
        idempotency_key: "concurrent-key".into(),
        data_space_id: None,
        expected_generation: None,
    };
    let s1 = service.clone();
    let i1 = input.clone();
    let s2 = service.clone();
    let i2 = input;
    let h1 = thread::spawn(move || s1.publish_task(i1));
    let h2 = thread::spawn(move || s2.publish_task(i2));
    let r1 = h1.join().unwrap().unwrap();
    let r2 = h2.join().unwrap().unwrap();
    assert_eq!(
        r1.operation_id, r2.operation_id,
        "同 key 只应有一个 operation"
    );
    assert_eq!(adapter.create_calls(), 1, "并发同 key 只能调用一次远端创建");
    assert!(matches!(r1.status.as_str(), "succeeded" | "pending"));
    assert!(matches!(r2.status.as_str(), "succeeded" | "pending"));

    cleanup(&db);
}

#[test]
fn concurrent_resolve_and_bind_leave_consistent_operation_and_link() {
    let adapter = FakeAdapter::new(vec![]);
    let (service, adapter, db) = service_with(adapter, "resolve-bind-race");
    let site_id = configure_site(&service);
    let (space_id, generation) = service.space_identity();
    let task = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "并发解除绑定".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
            },
            None,
        )
        .unwrap();
    let preview = service
        .prepare_publish(PreparePublishInput {
            task_id: task.id.clone(),
            site_id: site_id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                ..Default::default()
            },
            expected_revision: Some(task.revision),
        })
        .unwrap();
    adapter.set_create_mode(FakeCreateMode::Ambiguous);
    let unknown = service
        .publish_task(PublishInput {
            preview_id: preview.preview_id,
            preview_hash: preview.preview_hash,
            idempotency_key: "race-key".into(),
            data_space_id: None,
            expected_generation: None,
        })
        .unwrap();
    assert_eq!(unknown.status, "unknown");

    let mut remote = remote_task("900", "wait");
    remote.title = task.title.clone();
    adapter.insert_remote_task(remote);

    let resolve_input = ResolveUnknownOperationInput {
        operation_id: unknown.operation_id.clone(),
        data_space_id: Some(space_id),
        expected_generation: Some(generation),
        expected_revision: Some(task.revision),
        confirmed_not_created: true,
        reason: "并发核查确认未创建".into(),
        actor: Some("test".into()),
    };
    let bind_input = BindRemoteTaskInput {
        task_id: task.id.clone(),
        site_id,
        remote_id: "900".into(),
        expected_revision: Some(task.revision),
        operation_id: Some(unknown.operation_id.clone()),
        data_space_id: None,
        expected_generation: None,
    };

    let s1 = service.clone();
    let s2 = service.clone();
    let h1 = thread::spawn(move || s1.resolve_unknown_operation(resolve_input));
    let h2 = thread::spawn(move || s2.bind_remote_task(bind_input));
    let resolve_result = h1.join().unwrap();
    let bind_result = h2.join().unwrap();

    assert!(bind_result.is_ok(), "绑定本身应成功（远端存在）");
    let task_after = service.get_task_full(&task.id).unwrap();
    assert_eq!(
        task_after.remote.as_ref().map(|r| r.remote_id.as_str()),
        Some("900"),
        "最终必须保留绑定"
    );
    let op = service
        .get_operation(&unknown.operation_id)
        .unwrap()
        .unwrap();
    match resolve_result {
        Ok(resolved) => {
            assert_eq!(resolved.status, "resolved");
            assert_eq!(op.status, "resolved", "先解除时应保留 resolved 审计");
        }
        Err(err) => {
            assert_eq!(err.code, "CONFLICT", "绑定先成功时解除应被拒绝");
            assert_eq!(op.status, "succeeded");
        }
    }

    cleanup(&db);
}

#[test]
fn probe_cli_is_local_only_and_probe_site_updates_one_site() {
    let adapter = FakeAdapter::new(vec![]);
    let (service, _adapter, db) = service_with(adapter, "probe-scope");
    let site1 = service
        .create_site(IntegrationSiteInput {
            timezone: None,
            name: "站点一".into(),
            base_url: "http://one.local".into(),
            profile_ref: None,
            account: Some("alice".into()),
            display_name: None,
            execution_ids: vec![1],
            history_days: Some(90),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .unwrap();
    let site2 = service
        .create_site(IntegrationSiteInput {
            timezone: None,
            name: "站点二".into(),
            base_url: "http://two.local".into(),
            profile_ref: None,
            account: Some("alice".into()),
            display_name: None,
            execution_ids: vec![1],
            history_days: Some(90),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .unwrap();

    let probe = service.probe_cli().unwrap();
    assert!(probe.available);
    let after_cli = service.integration_config().unwrap();
    for site in after_cli.sites {
        assert!(
            site.cli_version.is_none(),
            "本地 CLI 探测不得写任何站点版本"
        );
    }

    let site_probe = service.probe_site(&site1.id).unwrap();
    assert!(site_probe.server_contact_ok);
    assert_eq!(site_probe.execution_count, 1);
    let after_site = service.integration_config().unwrap();
    let s1 = after_site.sites.iter().find(|s| s.id == site1.id).unwrap();
    let s2 = after_site.sites.iter().find(|s| s.id == site2.id).unwrap();
    assert!(s1.cli_version.is_some(), "只应更新被测试站点");
    assert!(s2.cli_version.is_none(), "不得覆盖其他站点");

    cleanup(&db);
}
