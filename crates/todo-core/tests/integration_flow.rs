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
    RemoteTaskData, SyncInput,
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
        outcome.tasks_updated, 2,
        "第一轮已落库的 1/2 被更新而非重复创建"
    );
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
    assert!(after_purge.tasks_skipped >= 1, "应作为 tombstone 跳过");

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
            site_id: Some(first_site),
            scope_id: None,
            mode: Some("full".into()),
        })
    });

    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("第一个同步应开始");
    let second = service.sync_now(SyncInput {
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
