//! 测试用 fake 禅道适配器。只在单元/集成测试中实例化；生产应用使用
//! `CliZenTaoAdapter`。它覆盖分页、失败页、重复页、发布超时/核验失败等场景。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use crate::integrations::{
    AdapterError, FetchedRemoteFile, RemoteFileMetadata, RemoteFilePrincipal, RemoteFileProbe,
    ZenTaoAdapter,
};
use crate::models::integration::{
    CliProbe, CreateRemoteTaskPayload, ExecutionInfo, OptionItem, RemoteTaskData, RemoteTaskPage,
    SiteConfig, SyncScope, ZenTaoContext,
};

#[derive(Clone, Debug)]
pub struct FakePage {
    pub items: Vec<RemoteTaskData>,
    pub total: Option<u64>,
    pub has_more: bool,
}

impl FakePage {
    pub fn new(items: Vec<RemoteTaskData>) -> Self {
        Self {
            items,
            total: None,
            has_more: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum FakeCreateMode {
    /// 成功创建并可在 get_task 中核验。
    Success,
    /// 超时/中断：远端结果未知。
    Ambiguous,
    /// 明确失败（未创建）。
    Error,
    /// 创建返回了编号，但随后的 GET 核验失败。
    VerifyFails,
}

#[derive(Clone, Debug)]
pub enum FakeFileResponse {
    /// 成功返回给定字节与 Content-Type。
    Bytes {
        content_type: Option<String>,
        body: Vec<u8>,
    },
    /// 稳定错误（401/403/404/超时等）。
    Error(AdapterError),
}

#[derive(Clone, Debug)]
pub enum FakeMetadataResponse {
    Ok {
        metadata: RemoteFileMetadata,
        principal: RemoteFilePrincipal,
    },
    Error(AdapterError),
}

pub struct FakeAdapter {
    pub pages: Mutex<Vec<FakePage>>,
    pub fail_pages: Mutex<HashSet<u32>>,
    pub duplicate_page: Mutex<Option<(u32, u32)>>,
    pub create_calls: AtomicUsize,
    pub create_mode: Mutex<FakeCreateMode>,
    pub remote_tasks: Mutex<HashMap<String, RemoteTaskData>>,
    pub verify_fails: Mutex<HashSet<String>>,
    /// 重核/详情 GET 的确定性错误注入（用于 403/404/CLI 退出等路径）。
    pub get_task_error: Mutex<Option<AdapterError>>,
    pub list_hook: Mutex<Option<Arc<dyn Fn(u32) + Send + Sync>>>,
    /// 受控下载的响应注入，按 file_id 索引；未配置时返回 AUTH_REQUIRED。
    pub file_responses: Mutex<HashMap<String, FakeFileResponse>>,
    /// 受控元数据校验响应，按 file_id 索引；未配置时 fail-closed。
    pub file_metadata: Mutex<HashMap<String, FakeMetadataResponse>>,
    /// 下载开始前的钩子（用于切库/站点变更等竞态测试）。
    pub fetch_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 元数据校验开始前的钩子（确定性屏障，不用 sleep）。
    pub metadata_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub metadata_calls: AtomicUsize,
    pub download_calls: AtomicUsize,
    /// 最近一次下载显式传入的 profile key（用于验证元数据/下载主体一致）。
    pub last_download_profile: Mutex<Option<String>>,
    pub context: Mutex<ZenTaoContext>,
    pub executions: Mutex<Vec<ExecutionInfo>>,
    pub probe: Mutex<CliProbe>,
    next_id: AtomicI64,
}

impl FakeAdapter {
    pub fn new(pages: Vec<FakePage>) -> Self {
        Self {
            pages: Mutex::new(pages),
            fail_pages: Mutex::new(HashSet::new()),
            duplicate_page: Mutex::new(None),
            create_calls: AtomicUsize::new(0),
            create_mode: Mutex::new(FakeCreateMode::Success),
            remote_tasks: Mutex::new(HashMap::new()),
            verify_fails: Mutex::new(HashSet::new()),
            get_task_error: Mutex::new(None),
            list_hook: Mutex::new(None),
            file_responses: Mutex::new(HashMap::new()),
            file_metadata: Mutex::new(HashMap::new()),
            fetch_hook: Mutex::new(None),
            metadata_hook: Mutex::new(None),
            metadata_calls: AtomicUsize::new(0),
            download_calls: AtomicUsize::new(0),
            last_download_profile: Mutex::new(None),
            context: Mutex::new(ZenTaoContext {
                site_id: "site-fake".into(),
                execution_id: 1,
                types: vec![OptionItem {
                    value: "devel".into(),
                    label: "开发".into(),
                }],
                users: vec![OptionItem {
                    value: "alice".into(),
                    label: "Alice".into(),
                }],
                stories: vec![OptionItem {
                    value: "108".into(),
                    label: "示例需求".into(),
                }],
                modules: vec![],
                required_fields: vec!["name".into(), "executionID".into()],
                capabilities: vec!["my.tasks".into(), "task.create".into()],
                warnings: vec![],
                fetched_at: chrono::Utc::now().to_rfc3339(),
            }),
            executions: Mutex::new(vec![ExecutionInfo {
                id: 1,
                name: "示例执行".into(),
                project: Some("示例项目".into()),
                status: Some("doing".into()),
            }]),
            probe: Mutex::new(CliProbe {
                available: true,
                version: Some("0.4.4-fake".into()),
                binary: Some("fake".into()),
                entry: None,
                capabilities: vec![
                    "my.tasks".into(),
                    "task.get".into(),
                    "task.create".into(),
                    "execution.list".into(),
                    "execution.team".into(),
                    "story.list".into(),
                ],
                error: None,
            }),
            next_id: AtomicI64::new(1000),
        }
    }

    pub fn set_fail_page(&self, page: u32, fail: bool) {
        let mut set = self.fail_pages.lock().unwrap();
        if fail {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    pub fn set_duplicate_page(&self, source: u32, target: u32) {
        *self.duplicate_page.lock().unwrap() = Some((source, target));
    }

    pub fn set_create_mode(&self, mode: FakeCreateMode) {
        *self.create_mode.lock().unwrap() = mode;
    }

    pub fn set_list_hook(&self, hook: Arc<dyn Fn(u32) + Send + Sync>) {
        *self.list_hook.lock().unwrap() = Some(hook);
    }

    pub fn create_calls(&self) -> usize {
        self.create_calls.load(Ordering::SeqCst)
    }

    pub fn insert_remote_task(&self, task: RemoteTaskData) {
        self.remote_tasks
            .lock()
            .unwrap()
            .insert(task.id.clone(), task);
    }

    pub fn set_get_task_error(&self, error: Option<AdapterError>) {
        *self.get_task_error.lock().unwrap() = error;
    }

    pub fn set_verify_fail(&self, remote_id: &str, fail: bool) {
        let mut set = self.verify_fails.lock().unwrap();
        if fail {
            set.insert(remote_id.to_string());
        } else {
            set.remove(remote_id);
        }
    }

    pub fn set_pages(&self, pages: Vec<FakePage>) {
        *self.pages.lock().unwrap() = pages;
    }

    /// 配置某个 fileID 的受控下载响应（成功字节或稳定错误）。
    pub fn set_file_response(&self, file_id: &str, response: FakeFileResponse) {
        self.file_responses
            .lock()
            .unwrap()
            .insert(file_id.to_string(), response);
    }

    pub fn set_fetch_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.fetch_hook.lock().unwrap() = Some(hook);
    }

    pub fn set_metadata_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.metadata_hook.lock().unwrap() = Some(hook);
    }

    pub fn set_file_metadata(
        &self,
        file_id: &str,
        metadata: RemoteFileMetadata,
        principal: RemoteFilePrincipal,
    ) {
        self.file_metadata.lock().unwrap().insert(
            file_id.to_string(),
            FakeMetadataResponse::Ok {
                metadata,
                principal,
            },
        );
    }

    pub fn set_file_metadata_error(&self, file_id: &str, error: AdapterError) {
        self.file_metadata
            .lock()
            .unwrap()
            .insert(file_id.to_string(), FakeMetadataResponse::Error(error));
    }

    pub fn metadata_calls(&self) -> usize {
        self.metadata_calls.load(Ordering::SeqCst)
    }

    pub fn download_calls(&self) -> usize {
        self.download_calls.load(Ordering::SeqCst)
    }

    pub fn last_download_profile(&self) -> Option<String> {
        self.last_download_profile.lock().unwrap().clone()
    }

    fn next_remote_id(&self) -> String {
        self.next_id.fetch_add(1, Ordering::SeqCst).to_string()
    }
}

impl ZenTaoAdapter for FakeAdapter {
    fn probe(&self) -> Result<CliProbe, AdapterError> {
        Ok(self.probe.lock().unwrap().clone())
    }

    fn list_my_tasks(
        &self,
        _site: &SiteConfig,
        _scope: &SyncScope,
        page: u32,
        page_size: u32,
    ) -> Result<RemoteTaskPage, AdapterError> {
        if let Some(hook) = self.list_hook.lock().unwrap().clone() {
            hook(page);
        }
        if self.fail_pages.lock().unwrap().contains(&page) {
            return Err(AdapterError::new(
                "FAKE_PAGE_FAILED",
                format!("fake 第 {} 页失败", page),
            ));
        }
        let dup = *self.duplicate_page.lock().unwrap();
        let effective = match dup {
            Some((source, target)) if target == page => source,
            _ => page,
        };
        let pages = self.pages.lock().unwrap();
        let idx = effective.saturating_sub(1) as usize;
        let (items, total, has_more) = if let Some(p) = pages.get(idx) {
            (p.items.clone(), p.total, p.has_more)
        } else {
            (Vec::new(), Some(0), false)
        };
        Ok(RemoteTaskPage {
            items,
            page,
            page_size,
            total,
            has_more,
            truncated: false,
            raw_meta: None,
        })
    }

    fn get_task(
        &self,
        _site: &SiteConfig,
        remote_id: &str,
    ) -> Result<RemoteTaskData, AdapterError> {
        if let Some(err) = self.get_task_error.lock().unwrap().clone() {
            return Err(err);
        }
        if self.verify_fails.lock().unwrap().contains(remote_id) {
            return Err(AdapterError::new(
                "FAKE_VERIFY_FAILED",
                format!("fake 无法核验任务 {}", remote_id),
            ));
        }
        self.remote_tasks
            .lock()
            .unwrap()
            .get(remote_id)
            .cloned()
            .ok_or_else(|| {
                AdapterError::non_retryable(
                    "REMOTE_NOT_FOUND",
                    format!("fake 远端任务 {} 不存在", remote_id),
                )
            })
    }

    fn list_execution_tasks(
        &self,
        _site: &SiteConfig,
        execution_id: i64,
        page: u32,
        page_size: u32,
    ) -> Result<RemoteTaskPage, AdapterError> {
        if let Some(hook) = self.list_hook.lock().unwrap().clone() {
            hook(page);
        }
        if self.fail_pages.lock().unwrap().contains(&page) {
            return Err(AdapterError::new(
                "FAKE_PAGE_FAILED",
                format!("fake 第 {} 页失败", page),
            ));
        }
        let dup = *self.duplicate_page.lock().unwrap();
        let effective = match dup {
            Some((source, target)) if target == page => source,
            _ => page,
        };
        let pages = self.pages.lock().unwrap();
        let (mut items, total, has_more) =
            if let Some(p) = pages.get(effective.saturating_sub(1) as usize) {
                (p.items.clone(), p.total, p.has_more)
            } else {
                (Vec::new(), Some(0), false)
            };
        // 模拟 `task list --execution-id`：只返回该执行的任务。
        items.retain(|t| t.execution_id == Some(execution_id));
        Ok(RemoteTaskPage {
            items,
            page,
            page_size,
            total,
            has_more,
            truncated: false,
            raw_meta: None,
        })
    }

    fn create_task(
        &self,
        _site: &SiteConfig,
        payload: &CreateRemoteTaskPayload,
    ) -> Result<RemoteTaskData, AdapterError> {
        self.create_calls.fetch_add(1, Ordering::SeqCst);
        let mode = self.create_mode.lock().unwrap().clone();
        match mode {
            FakeCreateMode::Ambiguous => Err(AdapterError::ambiguous(
                "FAKE_TIMEOUT",
                "fake 创建请求超时，远端结果未知",
            )),
            FakeCreateMode::Error => Err(AdapterError::non_retryable(
                "FAKE_CREATE_FAILED",
                "fake 创建明确失败",
            )),
            FakeCreateMode::Success | FakeCreateMode::VerifyFails => {
                let id = self.next_remote_id();
                let task = RemoteTaskData {
                    id: id.clone(),
                    title: payload.name.clone(),
                    description: payload.description.clone(),
                    status: "wait".into(),
                    closed_reason: None,
                    assigned_to: payload.assigned_to.clone(),
                    opened_by: Some("alice".into()),
                    finished_by: None,
                    closed_by: None,
                    canceled_by: None,
                    execution_id: Some(payload.execution_id),
                    project_id: Some(1),
                    story_id: payload.story_id,
                    module_id: payload.module_id,
                    task_type: payload.task_type.clone(),
                    priority: payload.priority,
                    estimate: payload.estimate_hours,
                    consumed: None,
                    left: None,
                    est_started: payload.est_started.clone(),
                    deadline: payload.deadline.clone(),
                    real_started: None,
                    finished_date: None,
                    closed_date: None,
                    canceled_date: None,
                    last_edited_date: Some(chrono::Utc::now().to_rfc3339()),
                    opened_date: Some(chrono::Utc::now().to_rfc3339()),
                    web_url: Some(format!("http://fake.local/task-view-{}.html", id)),
                    raw: json!({
                        "id": id,
                        "name": payload.name,
                        "execution": payload.execution_id,
                        "status": "wait"
                    }),
                };
                if matches!(mode, FakeCreateMode::Success) {
                    self.insert_remote_task(task.clone());
                } else {
                    self.set_verify_fail(&id, true);
                }
                Ok(task)
            }
        }
    }

    fn list_executions(&self, _site: &SiteConfig) -> Result<Vec<ExecutionInfo>, AdapterError> {
        Ok(self.executions.lock().unwrap().clone())
    }

    fn get_context(
        &self,
        site: &SiteConfig,
        execution_id: i64,
    ) -> Result<ZenTaoContext, AdapterError> {
        let mut ctx = self.context.lock().unwrap().clone();
        ctx.site_id = site.id.clone();
        ctx.execution_id = execution_id;
        Ok(ctx)
    }

    fn fetch_file(
        &self,
        _site: &SiteConfig,
        file_id: &str,
        max_bytes: u64,
        _timeout: Duration,
        profile_key: Option<&str>,
    ) -> Result<FetchedRemoteFile, AdapterError> {
        self.download_calls.fetch_add(1, Ordering::SeqCst);
        *self.last_download_profile.lock().unwrap() = profile_key
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        if let Some(hook) = self.fetch_hook.lock().unwrap().clone() {
            hook();
        }
        let response = self
            .file_responses
            .lock()
            .unwrap()
            .get(file_id)
            .cloned()
            .unwrap_or_else(|| {
                FakeFileResponse::Error(AdapterError::non_retryable(
                    "AUTH_REQUIRED",
                    "fake 未配置凭据",
                ))
            });
        match response {
            FakeFileResponse::Error(err) => Err(err),
            FakeFileResponse::Bytes { content_type, body } => {
                if body.len() as u64 > max_bytes {
                    return Err(AdapterError::non_retryable(
                        "TOO_LARGE",
                        "fake 响应超过字节上限",
                    ));
                }
                Ok(FetchedRemoteFile {
                    status: 200,
                    content_type,
                    bytes: body,
                })
            }
        }
    }

    fn fetch_file_metadata(
        &self,
        _site: &SiteConfig,
        file_id: &str,
        _timeout: Duration,
    ) -> Result<RemoteFileProbe, AdapterError> {
        self.metadata_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(hook) = self.metadata_hook.lock().unwrap().clone() {
            hook();
        }
        let response = self
            .file_metadata
            .lock()
            .unwrap()
            .get(file_id)
            .cloned()
            .unwrap_or_else(|| {
                FakeMetadataResponse::Error(AdapterError::non_retryable(
                    "AUTH_REQUIRED",
                    "fake 未配置元数据凭据",
                ))
            });
        match response {
            FakeMetadataResponse::Error(err) => Err(err),
            FakeMetadataResponse::Ok {
                metadata,
                principal,
            } => Ok(RemoteFileProbe {
                metadata,
                principal,
            }),
        }
    }
}

/// 构造一条测试远端任务。`status` 使用禅道原始值（wait/doing/done/pause/cancel/closed）。
pub fn remote_task(id: &str, status: &str) -> RemoteTaskData {
    RemoteTaskData {
        id: id.into(),
        title: format!("远端任务 {}", id),
        description: Some(format!("远端正文 {}", id)),
        status: status.into(),
        closed_reason: None,
        assigned_to: Some("alice".into()),
        opened_by: Some("alice".into()),
        finished_by: None,
        closed_by: None,
        canceled_by: None,
        execution_id: Some(1),
        project_id: Some(1),
        story_id: None,
        module_id: None,
        task_type: Some("devel".into()),
        priority: Some(2),
        estimate: Some(2.0),
        consumed: Some(1.5),
        left: Some(0.5),
        est_started: Some("2026-01-01".into()),
        deadline: Some("2026-01-10".into()),
        real_started: None,
        finished_date: None,
        closed_date: None,
        canceled_date: None,
        last_edited_date: Some("2026-01-02T03:04:05Z".into()),
        opened_date: Some("2026-01-01T00:00:00Z".into()),
        web_url: Some(format!(
            "http://fake.local/index.php?m=task&f=view&taskID={id}"
        )),
        raw: json!({
            "id": id,
            "name": format!("远端任务 {}", id),
            "status": status,
            "pri": 2,
            "estimate": 2.0,
            "consumed": 1.5,
            "left": 0.5
        }),
    }
}
