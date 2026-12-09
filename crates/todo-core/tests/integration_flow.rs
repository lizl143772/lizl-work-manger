//! 领域服务定向复测：临时独立库 + fake 适配器，不接触 dev 默认库或用户数据。

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::json;
use todo_core::integrations::fake::{
    remote_task, FakeAdapter, FakeCreateMode, FakeFileResponse, FakePage,
};
use todo_core::models::integration::{
    BindRemoteTaskInput, IntegrationSiteInput, PreparePublishInput, PublishFields, PublishInput,
    RemoteTaskData, ResolveUnknownOperationInput, SyncInput,
};
use todo_core::models::task::{TaskQuery, TaskUpdateInput};
use todo_core::{
    AdapterError, RemoteFileMetadata, RemoteFilePrincipal, WorkManagerService, ZenTaoAdapter,
};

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
                ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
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
        match WorkManagerService::open_with_registry(&db1, adapter.clone(), Some(registry.clone()))
        {
            Ok(s) => s,
            Err(e) => panic!("重新打开原库失败: {:?}", e),
        };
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

    // 以克隆库启动：默认拒绝且不打开/改写；只有显式允许才迁移并生成新身份。
    let db3 = dir.join("c.db");
    copy_db_with_sidecars(&db1, &db3);
    let err =
        match WorkManagerService::open_with_registry(&db3, adapter.clone(), Some(registry.clone()))
        {
            Ok(_) => panic!("启动克隆库必须被拒绝"),
            Err(e) => e,
        };
    assert_eq!(err.code, "CLONE_DATA_SPACE");
    let service3 =
        WorkManagerService::open_with_registry_options(&db3, adapter, Some(registry.clone()), true)
            .unwrap();
    assert_ne!(
        service3.space_identity().0,
        original_space,
        "显式允许应为克隆库生成新身份"
    );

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
                ..Default::default()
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
                ..Default::default()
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
                ..Default::default()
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

fn sidecars(path: &PathBuf) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    for suffix in ["-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{}", path.to_string_lossy(), suffix));
        if let Ok(bytes) = std::fs::read(&p) {
            out.push((suffix.to_string(), bytes));
        }
    }
    out
}

#[test]
fn clone_rejection_is_read_only_before_migration_and_recovery() {
    let dir = std::env::temp_dir().join(format!("wm-clone-ro-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.db");
    let clone = dir.join("clone.db");
    let other = dir.join("other.db");
    let registry = dir.join("space-registry.json");
    let adapter = Arc::new(FakeAdapter::new(vec![])) as Arc<dyn ZenTaoAdapter>;

    // 构造一个带 sending outbox 与 running sync_job 的源库，再降级为 v10 备份形态。
    let source_space = {
        let service = WorkManagerService::open(&source, adapter.clone()).unwrap();
        let site = service
            .create_site(IntegrationSiteInput {
                timezone: None,
                name: "源站点".into(),
                base_url: "http://source.local".into(),
                profile_ref: None,
                account: Some("alice".into()),
                display_name: None,
                execution_ids: vec![1],
                history_days: Some(90),
                interval_minutes: Some(5),
                enabled: Some(true),
            })
            .unwrap();
        let scope = service.integration_config().unwrap().scopes[0].clone();
        let task = service
            .create_task(
                todo_core::CreateTaskInput {
                    title: "备份中的任务".into(),
                    project_id: None,
                    description: None,
                    priority: None,
                    parent_id: None,
                ..Default::default()
                },
                None,
            )
            .unwrap();
        let (space_id, _) = service.space_identity();
        service
            .with_db(|db| {
                db.insert_outbox(
                    "op-sending",
                    &space_id,
                    &task.id,
                    &site.id,
                    Some(&scope.id),
                    "backup-key",
                    "hash",
                    "{}",
                    Some(task.revision),
                    None,
                )
            })
            .unwrap();
        service
            .with_db(|db| db.update_outbox("op-sending", "sending", 1, None, None, None))
            .unwrap();
        service
            .with_db(|db| db.create_sync_job(&scope, "full", &space_id, 1))
            .unwrap();
        space_id
    };

    {
        let conn = rusqlite::Connection::open(&source).unwrap();
        conn.execute_batch(
            "
            ALTER TABLE integration_sites DROP COLUMN timezone;
            ALTER TABLE operations DROP COLUMN resolved_at;
            ALTER TABLE operations DROP COLUMN resolved_by;
            ALTER TABLE operations DROP COLUMN resolution_reason;
            ALTER TABLE operations DROP COLUMN supersedes_operation_id;
            ALTER TABLE publish_outbox DROP COLUMN resolved_at;
            ALTER TABLE publish_outbox DROP COLUMN resolved_by;
            ALTER TABLE publish_outbox DROP COLUMN resolution_reason;
            ALTER TABLE publish_outbox DROP COLUMN supersedes_operation_id;
            ALTER TABLE sync_jobs DROP COLUMN snapshot_updates;
            ALTER TABLE sync_jobs DROP COLUMN warnings_json;
            ALTER TABLE sync_jobs DROP COLUMN recheck_checked;
            ALTER TABLE sync_jobs DROP COLUMN recheck_pending;
            ALTER TABLE remote_links DROP COLUMN last_rechecked_at;
            ALTER TABLE remote_links DROP COLUMN last_error;
            ALTER TABLE remote_links DROP COLUMN origin;
            ALTER TABLE tasks DROP COLUMN content_format;
            ALTER TABLE tasks DROP COLUMN raw_remote_html;
            ALTER TABLE tasks DROP COLUMN content_hash;
            ALTER TABLE tasks DROP COLUMN last_synced_desc_hash;
            ALTER TABLE tasks DROP COLUMN remote_desc_conflict;
            DROP INDEX IF EXISTS idx_tasks_assignee;
            DROP INDEX IF EXISTS idx_tasks_stage;
            ALTER TABLE tasks DROP COLUMN assignee;
            ALTER TABLE tasks DROP COLUMN source;
            ALTER TABLE tasks DROP COLUMN progress;
            ALTER TABLE tasks DROP COLUMN stage;
            ALTER TABLE tasks DROP COLUMN external_ref;
            DROP TABLE IF EXISTS agents;
            DROP TABLE IF EXISTS task_activity;
            DROP TABLE IF EXISTS remote_file_cache;
            DELETE FROM schema_migrations WHERE version >= 11;
            ",
        )
        .unwrap();
        let _: (i64, i64, i64) = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .unwrap();
    }
    for suffix in ["-wal", "-shm"] {
        let p = PathBuf::from(format!("{}{}", source.to_string_lossy(), suffix));
        if p.metadata().map(|m| m.len() == 0).unwrap_or(false) {
            let _ = std::fs::remove_file(p);
        }
    }
    copy_db_with_sidecars(&source, &clone);
    let registry_value = serde_json::json!({
        "spaces": { source_space.clone(): [source.to_string_lossy()] }
    });
    std::fs::write(&registry, registry_value.to_string()).unwrap();

    let before_bytes = std::fs::read(&clone).unwrap();
    let before_sidecars = sidecars(&clone);

    let assert_unchanged = |label: &str| {
        assert_eq!(
            std::fs::read(&clone).unwrap(),
            before_bytes,
            "{label}：克隆库字节必须不变"
        );
        assert_eq!(
            sidecars(&clone),
            before_sidecars,
            "{label}：不得新增/改写 -wal/-shm"
        );
        let conn = rusqlite::Connection::open(&clone).unwrap();
        let version: i64 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(version, 10, "{label}：schema 不得被迁移到 v11/v12");
        let outbox: String = conn
            .query_row(
                "SELECT state FROM publish_outbox WHERE operation_id = 'op-sending'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(outbox, "sending", "{label}：sending 记录不得被改写");
        let job: String = conn
            .query_row("SELECT state FROM sync_jobs LIMIT 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(job, "running", "{label}：running 记录不得被改写");
    };

    // 真实启动入口：克隆库默认拒绝，且在 Database::new 之前完成。
    let err = match WorkManagerService::open_with_registry(
        &clone,
        adapter.clone(),
        Some(registry.clone()),
    ) {
        Ok(_) => panic!("启动克隆库必须被拒绝"),
        Err(e) => e,
    };
    assert_eq!(err.code, "CLONE_DATA_SPACE", "{}", err.message);
    assert_unchanged("启动拒绝");

    // 真实切库入口：先打开另一个正常库，再尝试切到克隆库。
    let other_service =
        WorkManagerService::open_with_registry(&other, adapter.clone(), Some(registry.clone()))
            .unwrap();
    let err = other_service
        .switch_db_with_options(&clone, false)
        .expect_err("切库到克隆库必须被拒绝");
    assert_eq!(err.code, "CLONE_DATA_SPACE", "{}", err.message);
    assert_unchanged("切库拒绝");
    drop(other_service);

    // 显式允许才可迁移；但 sending/running 在途记录使身份重置被拒绝。
    let err = match WorkManagerService::open_with_registry_options(
        &clone,
        adapter,
        Some(registry.clone()),
        true,
    ) {
        Ok(_) => panic!("存在在途作业时身份重置必须被拒绝"),
        Err(e) => e,
    };
    assert_eq!(err.code, "CONFLICT", "{}", err.message);
    assert!(
        err.message.contains("进行中"),
        "应明确拒绝直到作业停稳: {}",
        err.message
    );
    let conn = rusqlite::Connection::open(&clone).unwrap();
    let outbox: String = conn
        .query_row(
            "SELECT state FROM publish_outbox WHERE operation_id = 'op-sending'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(outbox, "sending", "显式允许但仍不得恢复/改写 sending");
    let job: String = conn
        .query_row("SELECT state FROM sync_jobs LIMIT 1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(job, "running", "显式允许但仍不得恢复/改写 running");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn clone_identity_reset_migrates_space_refs_and_keeps_unknown_blocking() {
    let dir = std::env::temp_dir().join(format!("wm-clone-id-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("source.db");
    let clone = dir.join("clone.db");
    let registry = dir.join("space-registry.json");
    let fake = Arc::new(FakeAdapter::new(vec![]));
    let adapter = fake.clone() as Arc<dyn ZenTaoAdapter>;

    let (old_space, task_id, task_revision, preview, unknown, idem_task_id, scope_id) = {
        let service = WorkManagerService::open_with_registry(
            &source,
            adapter.clone(),
            Some(registry.clone()),
        )
        .unwrap();
        let site = service
            .create_site(IntegrationSiteInput {
                timezone: None,
                name: "克隆身份".into(),
                base_url: "http://clone.local".into(),
                profile_ref: None,
                account: Some("alice".into()),
                display_name: None,
                execution_ids: vec![1],
                history_days: Some(90),
                interval_minutes: Some(5),
                enabled: Some(true),
            })
            .unwrap();
        let scope = service.integration_config().unwrap().scopes[0].clone();
        let task = service
            .create_task(
                todo_core::CreateTaskInput {
                    title: "克隆中的 unknown".into(),
                    project_id: None,
                    description: None,
                    priority: None,
                    parent_id: None,
                ..Default::default()
                },
                None,
            )
            .unwrap();
        let preview = service
            .prepare_publish(PreparePublishInput {
                task_id: task.id.clone(),
                site_id: site.id,
                execution_id: 1,
                fields: PublishFields {
                    task_type: Some("devel".into()),
                    ..Default::default()
                },
                expected_revision: Some(task.revision),
            })
            .unwrap();
        fake.set_create_mode(FakeCreateMode::Ambiguous);
        let unknown = service
            .publish_task(PublishInput {
                preview_id: preview.preview_id.clone(),
                preview_hash: preview.preview_hash.clone(),
                idempotency_key: "unknown-clone-key".into(),
                data_space_id: None,
                expected_generation: None,
            })
            .unwrap();
        assert_eq!(unknown.status, "unknown");
        let idem_task = service
            .create_task(
                todo_core::CreateTaskInput {
                    title: "幂等键任务".into(),
                    project_id: None,
                    description: None,
                    priority: None,
                    parent_id: None,
                ..Default::default()
                },
                Some("local-idem-key".into()),
            )
            .unwrap();
        let (space_id, _) = service.space_identity();
        let job_id = service
            .with_db(|db| db.create_sync_job(&scope, "full", &space_id, 1))
            .unwrap();
        service
            .with_db(|db| db.finish_sync_job(&job_id, "succeeded", true, None))
            .unwrap();
        (
            space_id,
            task.id,
            task.revision,
            preview,
            unknown,
            idem_task.id,
            scope.id,
        )
    };

    copy_db_with_sidecars(&source, &clone);
    let service = WorkManagerService::open_with_registry_options(
        &clone,
        adapter.clone(),
        Some(registry.clone()),
        true,
    )
    .unwrap();
    let (new_space, _) = service.space_identity();
    assert_ne!(new_space, old_space);

    // 所有本地空间引用必须随新身份迁移。
    {
        let conn = rusqlite::Connection::open(&clone).unwrap();
        let outbox_space: String = conn
            .query_row(
                "SELECT space_id FROM publish_outbox WHERE operation_id = ?1",
                [unknown.operation_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(outbox_space, new_space, "publish_outbox 必须迁移");
        let idem_space: String = conn
            .query_row(
                "SELECT space_id FROM idempotency_keys WHERE key = 'local-idem-key'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(idem_space, new_space, "idempotency_keys 必须迁移");
        let job_space: String = conn
            .query_row(
                "SELECT data_space_id FROM sync_jobs WHERE scope_id = ?1 LIMIT 1",
                [scope_id.as_str()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(job_space, new_space, "sync_jobs 必须迁移");
    }

    // 旧 unknown 仍阻塞同任务发布，不能通过新身份重发绕过。
    let conflict = service.prepare_publish(PreparePublishInput {
        task_id: task_id.clone(),
        site_id: service.integration_config().unwrap().sites[0].id.clone(),
        execution_id: 1,
        fields: PublishFields {
            task_type: Some("devel".into()),
            ..Default::default()
        },
        expected_revision: Some(task_revision),
    });
    assert_eq!(conflict.unwrap_err().code, "CONFLICT");
    let republish_without_resolve = service.publish_task(PublishInput {
        preview_id: preview.preview_id.clone(),
        preview_hash: preview.preview_hash.clone(),
        idempotency_key: "new-key-after-clone".into(),
        data_space_id: Some(new_space.clone()),
        expected_generation: Some(service.space_identity().1),
    });
    assert_eq!(
        republish_without_resolve.unwrap_err().code,
        "CONFLICT",
        "新身份不能绕过原 unknown"
    );

    // 幂等键随身份迁移后仍返回原任务。
    let idem_replay = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "幂等键任务".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            },
            Some("local-idem-key".into()),
        )
        .unwrap();
    assert_eq!(idem_replay.id, idem_task_id);

    // 旧操作审计仍可追溯；解除后才允许重新发布。
    let op = service
        .get_operation(&unknown.operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(op.status, "unknown");
    let (space_now, generation_now) = service.space_identity();
    service
        .resolve_unknown_operation(ResolveUnknownOperationInput {
            operation_id: unknown.operation_id.clone(),
            data_space_id: Some(space_now),
            expected_generation: Some(generation_now),
            expected_revision: Some(service.get_task_full(&task_id).unwrap().revision),
            confirmed_not_created: true,
            reason: "克隆身份迁移后核查确认未创建".into(),
            actor: Some("test".into()),
        })
        .unwrap();
    fake.set_create_mode(FakeCreateMode::Success);
    let preview2 = service
        .prepare_publish(PreparePublishInput {
            task_id: task_id.clone(),
            site_id: service.integration_config().unwrap().sites[0].id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                ..Default::default()
            },
            expected_revision: Some(service.get_task_full(&task_id).unwrap().revision),
        })
        .unwrap();
    let republished = service
        .publish_task(PublishInput {
            preview_id: preview2.preview_id,
            preview_hash: preview2.preview_hash,
            idempotency_key: "after-resolve-key".into(),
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
    let old_op = service
        .get_operation(&unknown.operation_id)
        .unwrap()
        .unwrap();
    assert_eq!(old_op.status, "resolved");
    assert_eq!(
        old_op.resolution_reason.as_deref(),
        Some("克隆身份迁移后核查确认未创建")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancelled_terminal_states_are_excluded_from_completion_aggregates() {
    let mut t100 = remote_task("100", "doing");
    t100.execution_id = Some(1);
    let mut t101 = remote_task("101", "doing");
    t101.execution_id = Some(1);
    let mut t102 = remote_task("102", "doing");
    t102.execution_id = Some(1);
    let adapter = FakeAdapter::new(vec![FakePage {
        items: vec![t100.clone(), t101.clone(), t102.clone()],
        total: Some(3),
        has_more: false,
    }]);
    adapter.insert_remote_task(t100.clone());
    adapter.insert_remote_task(t101.clone());
    adapter.insert_remote_task(t102.clone());
    let (service, adapter, db) = service_with(adapter, "completion-visibility");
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
            .unwrap();
        service.refresh_sync_status();
    };

    // 纯本地完成不受远端取消口径影响。
    let local = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "纯本地完成".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    service
        .update_task_status(&local.id, todo_core::TaskStatus::Completed)
        .unwrap();

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let assert_completed = |expected: u64, label: &str| {
        let stats = service.get_task_stats().unwrap();
        assert_eq!(stats.completed, expected, "stats: {label}");
        let counts = service.get_task_counts().unwrap();
        assert_eq!(counts.completed, expected, "counts: {label}");
        let completed_page = service
            .list_tasks(TaskQuery {
                statuses: Some(vec![todo_core::TaskStatus::Completed]),
                page: Some(1),
                page_size: Some(200),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(completed_page.total, expected, "completed list: {label}");
        let activity = service.get_daily_activity(&today, &today).unwrap();
        let day = activity.first().map(|d| d.completed_count).unwrap_or(0);
        assert_eq!(day, expected, "calendar: {label}");
    };

    sync();
    assert_completed(1, "仅纯本地完成");

    // doing → done：远端 done 正常计入。
    let now = chrono::Utc::now().to_rfc3339();
    let mut done100 = remote_task("100", "done");
    done100.execution_id = Some(1);
    done100.finished_date = Some(now.clone());
    let mut done101 = remote_task("101", "done");
    done101.execution_id = Some(1);
    done101.finished_date = Some(now.clone());
    let mut done102 = remote_task("102", "done");
    done102.execution_id = Some(1);
    done102.finished_date = Some(now.clone());
    adapter.set_pages(vec![FakePage {
        items: vec![done100.clone(), done101.clone(), done102.clone()],
        total: Some(3),
        has_more: false,
    }]);
    adapter.insert_remote_task(done100.clone());
    adapter.insert_remote_task(done101.clone());
    adapter.insert_remote_task(done102.clone());
    sync();
    assert_completed(4, "纯本地 + 3 条远端 done");

    // done → cancel / closed-cancel / 未知终结：本地记录保留，但默认完成口径排除。
    let mut cancel100 = remote_task("100", "cancel");
    cancel100.execution_id = Some(1);
    cancel100.assigned_to = Some("bob".into());
    let mut closed_cancel101 = remote_task("101", "closed");
    closed_cancel101.execution_id = Some(1);
    closed_cancel101.closed_reason = Some("cancel".into());
    let mut unknown102 = remote_task("102", "closed");
    unknown102.execution_id = Some(1);
    unknown102.closed_reason = Some("weird-reason".into());
    adapter.set_pages(vec![FakePage {
        items: vec![
            cancel100.clone(),
            closed_cancel101.clone(),
            unknown102.clone(),
        ],
        total: Some(3),
        has_more: false,
    }]);
    adapter.insert_remote_task(cancel100);
    adapter.insert_remote_task(closed_cancel101);
    adapter.insert_remote_task(unknown102);
    sync();
    assert_completed(1, "取消/关闭取消/未知终结均排除");

    // 本地任务与原始完成时间仍保留（审计），只是不进入默认聚合。
    let survivors = all_tasks(&service);
    for id in ["100", "101", "102"] {
        let task = survivors
            .iter()
            .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some(id))
            .unwrap();
        assert_eq!(task.status, todo_core::TaskStatus::Completed);
        assert!(task.completed_at.is_some(), "原始完成时间应保留");
    }

    // 远端再次 done：恢复正常计入。
    adapter.set_pages(vec![FakePage {
        items: vec![done100],
        total: Some(1),
        has_more: false,
    }]);
    sync();
    assert_completed(2, "恢复 done 后重新计入");

    cleanup(&db);
}

fn run_sync_for(service: &WorkManagerService, site_id: &str) -> todo_core::SyncOutcome {
    service
        .sync_now(SyncInput {
            data_space_id: None,
            expected_generation: None,
            site_id: Some(site_id.to_string()),
            scope_id: None,
            mode: Some("full".into()),
        })
        .unwrap()
}

#[test]
fn recheck_budget_rotates_fairly_and_survives_restart() {
    let mut doing = Vec::new();
    let adapter = FakeAdapter::new(vec![]);
    for i in 0..5 {
        let id = format!("20{}", i);
        let mut task = remote_task(&id, "doing");
        task.execution_id = Some(1);
        adapter.insert_remote_task(task.clone());
        doing.push(task);
    }
    adapter.set_pages(vec![FakePage {
        items: doing,
        total: Some(5),
        has_more: false,
    }]);
    let (service, adapter, db) = service_with(adapter, "recheck-rotation");
    let site_id = configure_site(&service);
    let initial = run_sync_for(&service, &site_id);
    assert_eq!(
        initial.recheck_checked, 0,
        "页面本轮已观察的对象不应再次 GET"
    );
    assert_eq!(initial.recheck_pending, 0);
    assert_eq!(
        all_tasks(&service)
            .iter()
            .filter(|t| t.status == todo_core::TaskStatus::Completed)
            .count(),
        0
    );
    let second_identical = run_sync_for(&service, &site_id);
    assert_eq!(
        second_identical.recheck_checked, 0,
        "页面本轮已观察（即使未变化）的对象不应再次 GET"
    );

    // 全部移出执行，只能靠按 ID 重核看到 done；预算 2 迫使公平轮转。
    let now = chrono::Utc::now().to_rfc3339();
    for i in 0..5 {
        let id = format!("20{}", i);
        let mut task = remote_task(&id, "done");
        task.execution_id = Some(1);
        task.finished_date = Some(now.clone());
        adapter.insert_remote_task(task);
    }
    adapter.set_pages(vec![FakePage {
        items: vec![],
        total: Some(0),
        has_more: false,
    }]);
    service.set_recheck_budget(2);

    let first = run_sync_for(&service, &site_id);
    assert_eq!(first.recheck_checked, 2);
    assert_eq!(first.recheck_pending, 3);
    assert!(first.warnings.iter().any(|w| w.contains("剩余")));
    assert_eq!(
        all_tasks(&service)
            .iter()
            .filter(|t| t.status == todo_core::TaskStatus::Completed)
            .count(),
        2,
        "第一轮只应重核预算内的 2 条"
    );

    // 重启后 last_rechecked_at 持久，继续轮转直到全部覆盖。
    drop(service);
    let service2 =
        WorkManagerService::open(&db, adapter.clone() as Arc<dyn ZenTaoAdapter>).unwrap();
    service2.set_recheck_budget(2);
    run_sync_for(&service2, &site_id);
    let after_second = all_tasks(&service2)
        .iter()
        .filter(|t| t.status == todo_core::TaskStatus::Completed)
        .count();
    assert!(after_second >= 4, "第二轮应覆盖下一批: {after_second}");
    run_sync_for(&service2, &site_id);
    let completed = all_tasks(&service2)
        .iter()
        .filter(|t| t.status == todo_core::TaskStatus::Completed)
        .count();
    assert_eq!(completed, 5, "后续轮次必须覆盖最后对象，无饥饿");

    cleanup(&db);
}

#[test]
fn recheck_permission_or_not_found_is_partial_and_marks_link_inaccessible() {
    let mut doing = remote_task("300", "doing");
    doing.execution_id = Some(1);
    let adapter = FakeAdapter::new(vec![FakePage {
        items: vec![doing.clone()],
        total: Some(1),
        has_more: false,
    }]);
    adapter.insert_remote_task(doing.clone());
    let (service, adapter, db) = service_with(adapter, "recheck-errors");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let task_id = all_tasks(&service)[0].id.clone();
    let successful_success = service.sync_status().last_success_at.clone();

    adapter.set_pages(vec![FakePage {
        items: vec![],
        total: Some(0),
        has_more: false,
    }]);

    for (code, message) in [
        ("REMOTE_ERROR", "403 Forbidden"),
        ("REMOTE_NOT_FOUND", "404 Not Found"),
        ("CLI_EXIT", "HTTP 403 Forbidden"),
    ] {
        adapter.set_get_task_error(Some(AdapterError {
            code: code.into(),
            message: message.into(),
            retryable: code == "CLI_EXIT",
            ambiguous: false,
        }));
        let outcome = run_sync_for(&service, &site_id);
        assert_eq!(outcome.state, "partial", "{code} 必须明确 partial");
        assert!(
            outcome.warnings.iter().any(|w| w.contains("重核")),
            "{code}: {:?}",
            outcome.warnings
        );
        let task = service.get_task_full(&task_id).unwrap();
        assert_eq!(
            task.remote.as_ref().unwrap().availability,
            "inaccessible",
            "{code} 应标记 inaccessible"
        );
        assert_eq!(
            service.sync_status().last_success_at,
            successful_success,
            "{code} 不得推进 last_success"
        );
        assert_eq!(all_tasks(&service).len(), 1, "{code} 不得删除本地任务");
    }

    // 恢复可访问但内容未变时，也必须从 inaccessible 回到 active。
    adapter.set_get_task_error(None);
    adapter.insert_remote_task(doing);
    let outcome = run_sync_for(&service, &site_id);
    assert_eq!(outcome.state, "succeeded");
    let task = service.get_task_full(&task_id).unwrap();
    assert_eq!(task.remote.as_ref().unwrap().availability, "active");

    // 恢复可访问并 done 后回到 active + completed。
    let mut done = remote_task("300", "done");
    done.execution_id = Some(1);
    done.finished_date = Some(chrono::Utc::now().to_rfc3339());
    adapter.insert_remote_task(done);
    let outcome = run_sync_for(&service, &site_id);
    assert_eq!(outcome.state, "succeeded");
    let task = service.get_task_full(&task_id).unwrap();
    assert_eq!(task.status, todo_core::TaskStatus::Completed);
    assert_eq!(task.remote.as_ref().unwrap().availability, "active");

    cleanup(&db);
}

/// item110 来源标识：origin 必须反映关联的真实建立方式，本地任务不误标，
/// 且不可访问时来源仍然保留（来源与同步可用性分开）。
#[test]
fn source_origin_reflects_import_publish_and_bind() {
    // 1) 同步导入 → origin = imported。
    let mut importing = remote_task("5", "wait");
    importing.execution_id = Some(1);
    let adapter = FakeAdapter::new(vec![FakePage {
        items: vec![importing.clone()],
        total: Some(1),
        has_more: false,
    }]);
    adapter.insert_remote_task(importing.clone());
    let (service, adapter, db) = service_with(adapter, "origin");
    let site_id = configure_site(&service);
    let outcome = run_sync_for(&service, &site_id);
    assert_eq!(outcome.state, "succeeded");

    let imported = all_tasks(&service)
        .into_iter()
        .find(|t| t.remote.as_ref().map(|r| r.remote_id.as_str()) == Some("5"))
        .expect("导入任务应存在");
    let remote = imported.remote.as_ref().expect("导入任务应带来源");
    assert_eq!(remote.provider, "zentao");
    assert_eq!(remote.origin, "imported");
    assert_eq!(remote.site_id, site_id);
    assert!(remote.web_url.is_some());
    assert_eq!(
        imported.title.contains("禅道"),
        false,
        "来源判定不依赖标题内容"
    );

    // 2) 本地普通任务不误标：没有 remote_links 就没有来源。
    let local = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "纯本地任务，标题里故意带禅道两个字".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let loaded = service.get_task_full(&local.id).unwrap();
    assert!(
        loaded.remote.is_none(),
        "本地任务即使标题包含“禅道”也不能有来源标识"
    );

    // 3) 本地任务发布 → origin = published。
    let preview = service
        .prepare_publish(PreparePublishInput {
            task_id: local.id.clone(),
            site_id: site_id.clone(),
            execution_id: 1,
            fields: PublishFields {
                task_type: Some("devel".into()),
                assigned_to: Some("alice".into()),
                ..Default::default()
            },
            expected_revision: Some(loaded.revision),
        })
        .unwrap();
    let published = service
        .publish_task(PublishInput {
            expected_generation: None,
            preview_id: preview.preview_id,
            preview_hash: preview.preview_hash,
            idempotency_key: "origin-publish-key".into(),
            data_space_id: None,
        })
        .unwrap();
    assert_eq!(published.status, "succeeded");
    let after_publish = service.get_task_full(&local.id).unwrap();
    assert_eq!(
        after_publish.remote.as_ref().unwrap().origin,
        "published",
        "发布建立的关联必须标为 published"
    );

    // 4) 手动绑定新远端对象 → origin = bound。
    let mut bound_remote = remote_task("77", "doing");
    bound_remote.execution_id = Some(1);
    adapter.insert_remote_task(bound_remote);
    let binder = service
        .create_task(
            todo_core::CreateTaskInput {
                title: "手动绑定用任务".into(),
                project_id: None,
                description: None,
                priority: None,
                parent_id: None,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    service
        .bind_remote_task(BindRemoteTaskInput {
            task_id: binder.id.clone(),
            site_id: site_id.clone(),
            remote_id: "77".into(),
            expected_revision: Some(binder.revision),
            operation_id: None,
            data_space_id: None,
            expected_generation: None,
        })
        .unwrap();
    let after_bind = service.get_task_full(&binder.id).unwrap();
    assert_eq!(after_bind.remote.as_ref().unwrap().origin, "bound");

    // 5) 对已同步导入的活跃关联重复绑定是刷新，不是重建：
    //    不能把 imported 改写成 bound。
    service
        .bind_remote_task(BindRemoteTaskInput {
            task_id: imported.id.clone(),
            site_id: site_id.clone(),
            remote_id: "5".into(),
            expected_revision: None,
            operation_id: None,
            data_space_id: None,
            expected_generation: None,
        })
        .unwrap();
    let reloaded = service.get_task_full(&imported.id).unwrap();
    assert_eq!(
        reloaded.remote.as_ref().unwrap().origin,
        "imported",
        "重复绑定同一活跃关联不得改写既有来源"
    );

    cleanup(&db);
}

/// item110：远端不可访问（离线/权限失败）时来源标签不消失，
/// 来源与同步可用性是两个独立字段。
#[test]
fn source_label_survives_inaccessible_remote() {
    let mut doing = remote_task("9", "doing");
    doing.execution_id = Some(1);
    let adapter = FakeAdapter::new(vec![FakePage {
        items: vec![doing.clone()],
        total: Some(1),
        has_more: false,
    }]);
    let (service, adapter, db) = service_with(adapter, "origin-inaccessible");
    let site_id = configure_site(&service);
    let outcome = run_sync_for(&service, &site_id);
    assert_eq!(outcome.state, "succeeded");

    // 第二轮：页面清空 + GET 重核失败 → 链接 inaccessible，但导入来源保留。
    adapter.set_pages(vec![FakePage {
        items: vec![],
        total: Some(0),
        has_more: false,
    }]);
    adapter.set_get_task_error(Some(AdapterError {
        code: "REMOTE_ERROR".into(),
        message: "403 Forbidden".into(),
        retryable: false,
        ambiguous: false,
    }));
    let outcome = run_sync_for(&service, &site_id);
    assert_eq!(outcome.state, "partial");

    let task = &all_tasks(&service)[0];
    let remote = task.remote.as_ref().expect("不可访问时来源仍应返回");
    assert_eq!(remote.origin, "imported");
    assert_eq!(remote.provider, "zentao");
    assert_eq!(remote.availability, "inaccessible");
    assert_eq!(all_tasks(&service).len(), 1, "不得删除本地任务");

    cleanup(&db);
}

// ---------- item114 r2 受控远端图片读取 ----------

fn png_bytes(seed: u8) -> Vec<u8> {
    let mut v = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    v.push(seed);
    v.extend_from_slice(&[0u8; 32]);
    v
}

fn remote_task_with_image(id: &str) -> RemoteTaskData {
    let mut task = remote_task(id, "wait");
    let desc = r#"<p><img src="{91.png}" alt="index.php?m=file&amp;f=read&amp;t=png&amp;fileID=91" /></p>"#;
    task.description = Some(desc.to_string());
    task.raw = json!({"id": id, "name": task.title, "status": "wait", "desc": desc});
    task
}

fn setup_image_service(tag: &str) -> (Arc<WorkManagerService>, Arc<FakeAdapter>, PathBuf) {
    let adapter = FakeAdapter::new(vec![FakePage::new(vec![remote_task_with_image("1")])]);
    let (service, adapter, db) = service_with(adapter, tag);
    service.set_remote_file_cache_root(db.parent().unwrap().join("remote-file-cache"));
    (service, adapter, db)
}

fn image_attachment_id(service: &WorkManagerService) -> (String, String) {
    let task = all_tasks(service)
        .into_iter()
        .next()
        .expect("同步后应有任务");
    let view = service.get_task_content(&task.id, false).unwrap();
    let att = view
        .attachments
        .iter()
        .find(|a| a.source == "zentao")
        .expect("应解析出站内图片");
    (task.id, att.id.clone())
}

fn test_principal(account: &str, server: &str) -> RemoteFilePrincipal {
    RemoteFilePrincipal {
        account: account.into(),
        server: server.into(),
        key: format!("{}@{}", account, server),
    }
}

fn test_metadata(remote_id: &str) -> RemoteFileMetadata {
    RemoteFileMetadata {
        file_id: "91".into(),
        filename: Some("截图.png".into()),
        extension: Some("png".into()),
        object_type: Some("task".into()),
        object_id: Some(remote_id.into()),
    }
}

fn set_image_metadata(adapter: &FakeAdapter, remote_id: &str, account: &str, server: &str) {
    adapter.set_file_metadata(
        "91",
        test_metadata(remote_id),
        test_principal(account, server),
    );
}

fn set_image_bytes(adapter: &FakeAdapter, bytes: Vec<u8>) {
    adapter.set_file_response(
        "91",
        FakeFileResponse::Bytes {
            content_type: Some("application/octet-stream".into()),
            body: bytes,
        },
    );
}

fn set_download_error(adapter: &FakeAdapter, code: &str) {
    adapter.set_file_response(
        "91",
        FakeFileResponse::Error(AdapterError::non_retryable(code, "fake 下载失败")),
    );
}

fn image_cache_dir(db: &PathBuf, service: &WorkManagerService, site_id: &str) -> PathBuf {
    let (space_id, _) = service.space_identity();
    db.parent()
        .unwrap()
        .join("remote-file-cache")
        .join(space_id)
        .join(site_id)
}

fn disable_site(service: &WorkManagerService, site_id: &str) {
    service
        .update_site(
            site_id,
            IntegrationSiteInput {
                timezone: None,
                name: "fake".into(),
                base_url: "http://fake.local".into(),
                profile_ref: Some("default".into()),
                account: Some("alice".into()),
                display_name: Some("Alice".into()),
                execution_ids: vec![1],
                history_days: Some(0),
                interval_minutes: Some(5),
                enabled: Some(false),
            },
        )
        .unwrap();
}

#[test]
fn controlled_image_fetch_revalidates_metadata_and_serves_cache() {
    let (service, adapter, db) = setup_image_service("remote-image-cache");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);
    let principal = test_principal("alice", "http://fake.local");

    let bytes = png_bytes(1);
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, bytes.clone());

    let first = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();
    assert_eq!(first.mime, "image/png");
    assert_eq!(first.data, bytes);
    assert!(!first.from_cache);
    assert_eq!(first.read_state, "downloaded");
    assert_eq!(first.principal_key, principal.key);
    assert_eq!(adapter.metadata_calls(), 1);
    assert_eq!(adapter.download_calls(), 1);
    assert_eq!(adapter.last_download_profile(), Some(principal.key.clone()));

    // 第二次仍必须回源校验元数据；元数据通过后直接交付缓存，不再下载。
    set_download_error(&adapter, "REMOTE_UNAVAILABLE");
    let second = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();
    assert!(second.from_cache);
    assert_eq!(second.data, bytes);
    assert_eq!(second.sha256, first.sha256);
    assert_eq!(adapter.metadata_calls(), 2);
    assert_eq!(adapter.download_calls(), 1, "缓存命中不应重新下载");

    // 元数据视图应标注 cached，且仍不夹带 base64；内联 files 为空不影响校验。
    let view = service.get_task_content(&task_id, false).unwrap();
    let att = view
        .attachments
        .iter()
        .find(|a| a.id == attachment_id)
        .unwrap();
    assert_eq!(att.read_state, "cached");
    assert_eq!(att.cache_state, "cached");
    assert_eq!(att.cached_sha256.as_deref(), Some(first.sha256.as_str()));
    assert!(!serde_json::to_string(&view).unwrap().contains("data:image"));

    cleanup(&db);
}

#[test]
fn controlled_image_fetch_rejects_metadata_auth_html_and_oversize() {
    let (service, adapter, db) = setup_image_service("remote-image-reject");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);

    // 元数据阶段 401：不得交付任何字节，也不应发起下载。
    adapter.set_file_metadata_error(
        "91",
        AdapterError::non_retryable("AUTH_REQUIRED", "需要登录"),
    );
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "AUTH_REQUIRED");
    assert_eq!(err.next_action.as_deref(), Some("login_zentao_cli"));
    assert_eq!(adapter.download_calls(), 0);

    // 元数据 404。
    adapter.set_file_metadata_error("91", AdapterError::non_retryable("NOT_FOUND", "不存在"));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "NOT_FOUND");

    // 元数据网络失败：不得交付旧字节。
    adapter.set_file_metadata_error("91", AdapterError::new("REMOTE_UNAVAILABLE", "网络失败"));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "REMOTE_UNAVAILABLE");

    // 200 HTML（登录页）不能当图片。
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    adapter.set_file_response(
        "91",
        FakeFileResponse::Bytes {
            content_type: Some("text/html".into()),
            body: b"<html><body>login</body></html>".to_vec(),
        },
    );
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "UNSUPPORTED_MEDIA_TYPE");

    // 魔数与声明不一致。
    adapter.set_file_response(
        "91",
        FakeFileResponse::Bytes {
            content_type: Some("image/jpeg".into()),
            body: png_bytes(2),
        },
    );
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "UNSUPPORTED_MEDIA_TYPE");

    // 超限。
    set_image_bytes(&adapter, png_bytes(3));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, Some(4))
        .unwrap_err();
    assert_eq!(err.code, "TOO_LARGE");

    cleanup(&db);
}

#[test]
fn controlled_image_cache_is_invalidated_on_permission_revocation() {
    let (service, adapter, db) = setup_image_service("remote-image-revoke");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);

    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(4));
    service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();
    let record = service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .expect("应写入缓存记录");
    let cache_path = image_cache_dir(&db, &service, &site_id).join(&record.cache_key);
    assert!(cache_path.is_file());

    // 登录过期/撤权：元数据 401 → 缓存记录与文件都被清理，且不交付旧字节。
    adapter.set_file_metadata_error(
        "91",
        AdapterError::non_retryable("AUTH_REQUIRED", "登录已过期"),
    );
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "AUTH_REQUIRED");
    assert!(service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .is_none());
    assert!(!cache_path.exists());

    // 重新缓存后元数据 404 同样失效。
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(5));
    service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();
    adapter.set_file_metadata_error("91", AdapterError::non_retryable("NOT_FOUND", "已删除"));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "NOT_FOUND");
    assert!(service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .is_none());

    // 网络失败：不交付旧字节，但不删除仍可能有效的缓存记录。
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(6));
    service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();
    adapter.set_file_metadata_error("91", AdapterError::new("REMOTE_UNAVAILABLE", "网络失败"));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "REMOTE_UNAVAILABLE");
    assert!(service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .is_some());

    cleanup(&db);
}

#[test]
fn controlled_image_fetch_requires_metadata_to_prove_task_relation() {
    let (service, adapter, db) = setup_image_service("remote-image-relation");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);
    set_image_bytes(&adapter, png_bytes(7));

    // objectType 不是 task：无法证明属于当前任务，明确拒绝。
    let mut story = test_metadata("1");
    story.object_type = Some("story".into());
    adapter.set_file_metadata("91", story, test_principal("alice", "http://fake.local"));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "FORBIDDEN");
    assert_eq!(adapter.download_calls(), 0);

    // objectID 与当前远端任务不一致。
    let mut other_task = test_metadata("999");
    other_task.object_id = Some("999".into());
    adapter.set_file_metadata(
        "91",
        other_task,
        test_principal("alice", "http://fake.local"),
    );
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "NOT_FOUND");

    // 缺少 objectType/objectID：不能猜测。
    let mut missing = test_metadata("1");
    missing.object_type = None;
    missing.object_id = None;
    adapter.set_file_metadata("91", missing, test_principal("alice", "http://fake.local"));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "FORBIDDEN");

    cleanup(&db);
}

#[test]
fn controlled_image_cache_is_bound_to_resolved_principal() {
    let (service, adapter, db) = setup_image_service("remote-image-principal");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);

    let principal_a = test_principal("alice", "http://fake.local");
    let principal_b = test_principal("bob", "http://fake.local");
    let bytes_a = png_bytes(8);
    let bytes_b = png_bytes(9);

    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, bytes_a.clone());
    let fetched_a = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();
    assert_eq!(fetched_a.principal_key, principal_a.key);
    let record_a = service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .unwrap();
    assert_eq!(
        record_a.principal_key.as_deref(),
        Some(principal_a.key.as_str())
    );
    let old_path = image_cache_dir(&db, &service, &site_id).join(&record_a.cache_key);

    // 当前登录主体换成 B：不得交付 A 的旧字节；按 B 重新下载并更新主体绑定。
    set_image_metadata(&adapter, "1", "bob", "http://fake.local");
    set_image_bytes(&adapter, bytes_b.clone());
    let fetched_b = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();
    assert!(!fetched_b.from_cache);
    assert_eq!(fetched_b.data, bytes_b);
    assert_eq!(fetched_b.principal_key, principal_b.key);
    assert_eq!(
        adapter.last_download_profile(),
        Some(principal_b.key.clone())
    );
    let record_b = service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .unwrap();
    assert_eq!(
        record_b.principal_key.as_deref(),
        Some(principal_b.key.as_str())
    );
    assert!(!old_path.exists(), "旧主体缓存文件应被清理");

    // 新主体不可见：拒绝并清理当前记录。
    adapter.set_file_metadata_error(
        "91",
        AdapterError::non_retryable("AUTH_REQUIRED", "B 无权访问"),
    );
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "AUTH_REQUIRED");
    assert!(service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .is_none());

    cleanup(&db);
}

#[test]
fn controlled_image_fetch_enforces_task_visibility_and_site_isolation() {
    let (service, adapter, db) = setup_image_service("remote-image-isolation");
    let site_a = configure_site(&service);
    run_sync_for(&service, &site_a);
    let (task_a, attachment_a) = image_attachment_id(&service);
    let bytes_a = png_bytes(10);
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, bytes_a.clone());
    let fetched_a = service
        .fetch_task_attachment(&task_a, &attachment_a, None)
        .unwrap();
    assert_eq!(fetched_a.data, bytes_a);

    // 另一个站点的同名 fileID 不能复用 A 的缓存。
    let site_b = service
        .create_site(IntegrationSiteInput {
            timezone: None,
            name: "站点B".into(),
            base_url: "http://site-b.local:8080".into(),
            profile_ref: Some("default".into()),
            account: Some("alice".into()),
            display_name: None,
            execution_ids: vec![1],
            history_days: Some(0),
            interval_minutes: Some(5),
            enabled: Some(true),
        })
        .unwrap()
        .id;
    adapter.set_pages(vec![FakePage::new(vec![remote_task_with_image("2")])]);
    run_sync_for(&service, &site_b);
    let task_b = all_tasks(&service)
        .into_iter()
        .find(|t| {
            t.remote
                .as_ref()
                .map(|r| r.site_id == site_b)
                .unwrap_or(false)
        })
        .expect("站点B的任务");
    let view_b = service.get_task_content(&task_b.id, false).unwrap();
    let attachment_b = view_b
        .attachments
        .iter()
        .find(|a| a.source == "zentao")
        .unwrap()
        .id
        .clone();
    let bytes_b = png_bytes(11);
    set_image_metadata(&adapter, "2", "alice", "http://site-b.local:8080");
    set_image_bytes(&adapter, bytes_b.clone());
    let fetched_b = service
        .fetch_task_attachment(&task_b.id, &attachment_b, None)
        .unwrap();
    assert_eq!(fetched_b.data, bytes_b, "不同站点必须使用各自缓存");
    assert_ne!(fetched_b.sha256, fetched_a.sha256);

    // 任务可见性：没有该附件的本地任务不能用裸 fileID/attachment_id 读取。
    let local = service
        .create_task(
            todo_core::models::task::CreateTaskInput {
                title: "无远端图片".into(),
                project_id: None,
                description: Some("纯本地".into()),
                priority: None,
                parent_id: None,
                ..Default::default()
            },
            None,
        )
        .unwrap();
    let err = service
        .fetch_task_attachment(&local.id, &attachment_a, None)
        .unwrap_err();
    assert_eq!(err.code, "NOT_FOUND");

    // 站点停用后不能继续读取，且旧缓存被清理。
    disable_site(&service, &site_a);
    let err = service
        .fetch_task_attachment(&task_a, &attachment_a, None)
        .unwrap_err();
    assert_eq!(err.code, "FORBIDDEN");
    assert_eq!(
        service
            .with_db(|db| db.list_remote_file_cache_for_site(&site_a))
            .unwrap()
            .len(),
        0,
        "停用站点应清理旧缓存元数据"
    );

    cleanup(&db);
}

#[test]
fn controlled_image_fetch_does_not_write_new_space_after_switch() {
    let (service, adapter, db) = setup_image_service("remote-image-switch");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(20));
    let other = temp_db("remote-image-switch-target");
    let other_for_hook = other.clone();
    let service_for_hook = service.clone();
    adapter.set_fetch_hook(Arc::new(move || {
        let _ = service_for_hook.switch_db(&other_for_hook);
    }));

    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "DATA_SPACE_CHANGED");
    assert_eq!(
        service
            .with_db(|db| db.list_remote_file_cache())
            .unwrap()
            .len(),
        0,
        "切库后在途读取不得写入新库"
    );

    cleanup(&db);
    cleanup(&other);
}

#[test]
fn controlled_image_fetch_cancels_when_site_changes_during_metadata() {
    let (service, adapter, db) = setup_image_service("remote-image-site-metadata");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(21));
    let service_for_hook = service.clone();
    let site_for_hook = site_id.clone();
    adapter.set_metadata_hook(Arc::new(move || {
        disable_site(&service_for_hook, &site_for_hook);
    }));

    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "SITE_CHANGED");
    assert_eq!(adapter.download_calls(), 0, "站点变化后不得继续下载");
    assert_eq!(
        service
            .with_db(|db| db.list_remote_file_cache_for_site(&site_id))
            .unwrap()
            .len(),
        0
    );

    cleanup(&db);
}

#[test]
fn controlled_image_fetch_cancels_when_site_changes_during_download() {
    let (service, adapter, db) = setup_image_service("remote-image-site-download");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(22));
    let service_for_hook = service.clone();
    let site_for_hook = site_id.clone();
    adapter.set_fetch_hook(Arc::new(move || {
        disable_site(&service_for_hook, &site_for_hook);
    }));

    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "SITE_CHANGED");
    assert_eq!(
        service
            .with_db(|db| db.list_remote_file_cache_for_site(&site_id))
            .unwrap()
            .len(),
        0,
        "站点变化后不得落入旧身份缓存"
    );

    cleanup(&db);
}

#[test]
fn controlled_image_fetch_cancels_when_site_changes_before_cache_return() {
    let (service, adapter, db) = setup_image_service("remote-image-site-cache-hit");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(23));
    service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();

    let service_for_hook = service.clone();
    let site_for_hook = site_id.clone();
    adapter.set_metadata_hook(Arc::new(move || {
        disable_site(&service_for_hook, &site_for_hook);
    }));
    let err = service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap_err();
    assert_eq!(err.code, "SITE_CHANGED");
    assert_eq!(adapter.download_calls(), 1, "缓存命中不应重新下载");
    assert_eq!(
        service
            .with_db(|db| db.list_remote_file_cache_for_site(&site_id))
            .unwrap()
            .len(),
        0
    );

    cleanup(&db);
}

#[test]
fn controlled_image_cache_cleanup_removes_only_orphan_cache_files() {
    let (service, adapter, db) = setup_image_service("remote-image-orphan");
    let site_id = configure_site(&service);
    run_sync_for(&service, &site_id);
    let (task_id, attachment_id) = image_attachment_id(&service);
    set_image_metadata(&adapter, "1", "alice", "http://fake.local");
    set_image_bytes(&adapter, png_bytes(24));
    service
        .fetch_task_attachment(&task_id, &attachment_id, None)
        .unwrap();

    let dir = image_cache_dir(&db, &service, &site_id);
    let orphan = dir.join("999-0123456789abcdef.png");
    let keep = dir.join("keep.txt");
    let subdir = dir.join("sub");
    std::fs::write(&orphan, b"orphan").unwrap();
    std::fs::write(&keep, b"keep").unwrap();
    std::fs::create_dir_all(&subdir).unwrap();

    service.cleanup_remote_file_cache().unwrap();
    assert!(!orphan.exists(), "无记录引用的缓存文件应被清理");
    assert!(keep.exists(), "非缓存命名的文件不得删除");
    assert!(subdir.is_dir(), "不得递归进入/删除子目录");
    let record = service
        .with_db(|db| db.get_remote_file_cache(&site_id, "91"))
        .unwrap()
        .unwrap();
    assert!(dir.join(record.cache_key).is_file(), "被引用缓存必须保留");

    cleanup(&db);
}
