//! 禅道适配器端口。真实实现调用官方 CLI（固定 argv，不经 shell 拼接），
//! 测试使用 fake 实现；服务层只依赖这个 trait。

pub mod fake;
pub mod time;
pub mod zentao;

use serde::{Deserialize, Serialize};
use std::time::Duration;

use crate::models::integration::{
    CliProbe, CreateRemoteTaskPayload, ExecutionInfo, RemoteTaskData, RemoteTaskPage, SiteConfig,
    SyncScope, ZenTaoContext,
};

/// 受控下载返回的原始响应。响应体已由传输层限制在调用方给出的字节上限内。
#[derive(Clone, Debug)]
pub struct FetchedRemoteFile {
    pub status: u16,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// 适配器错误。`ambiguous` 表示远端结果未知（超时/连接中断），
/// 发布流程必须据此标记 unknown，不能盲目重发。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdapterError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub ambiguous: bool,
}

impl AdapterError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: true,
            ambiguous: false,
        }
    }

    pub fn ambiguous(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
            ambiguous: true,
        }
    }

    pub fn non_retryable(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
            ambiguous: false,
        }
    }
}

pub trait ZenTaoAdapter: Send + Sync {
    /// 探测 CLI 是否可用、版本与离线 help 证明的能力。
    fn probe(&self) -> Result<CliProbe, AdapterError>;

    /// 分页获取“指派给我”的任务（保留给按“我的”tab 的补充路径）。
    fn list_my_tasks(
        &self,
        site: &SiteConfig,
        scope: &SyncScope,
        page: u32,
        page_size: u32,
    ) -> Result<RemoteTaskPage, AdapterError>;

    /// 按指定执行分页获取**全部状态**的任务（`task list --browse-type all`）。
    /// 同步用它保证已映射任务即使被改指派/关闭/取消仍能持续观察；
    /// 新导入是否属于“本人相关”由服务层过滤。
    fn list_execution_tasks(
        &self,
        site: &SiteConfig,
        execution_id: i64,
        page: u32,
        page_size: u32,
    ) -> Result<RemoteTaskPage, AdapterError>;

    /// 按远端任务 ID 读取详情（发布后核验、绑定已有任务使用）。
    fn get_task(&self, site: &SiteConfig, remote_id: &str) -> Result<RemoteTaskData, AdapterError>;

    /// 创建远端任务。超时等不确定结果必须返回 `ambiguous = true`。
    fn create_task(
        &self,
        site: &SiteConfig,
        payload: &CreateRemoteTaskPayload,
    ) -> Result<RemoteTaskData, AdapterError>;

    /// 执行列表（设置页选择同步范围）。
    fn list_executions(&self, site: &SiteConfig) -> Result<Vec<ExecutionInfo>, AdapterError>;

    /// 发布前置上下文：类型、执行成员、需求、模块与必填字段。
    fn get_context(
        &self,
        site: &SiteConfig,
        execution_id: i64,
    ) -> Result<ZenTaoContext, AdapterError>;

    /// 受控读取远端附件（仅供站内图片按需加载）。
    ///
    /// 实现必须以固定 API 路径 + 已配置站点 origin 构造请求，禁止跟随重定向、
    /// 禁止转发凭据到其他 origin，并在 `max_bytes` 处截断/报错。默认实现表示
    /// 该适配器不支持下载。
    fn fetch_file(
        &self,
        _site: &SiteConfig,
        _file_id: &str,
        _max_bytes: u64,
        _timeout: Duration,
    ) -> Result<FetchedRemoteFile, AdapterError> {
        Err(AdapterError::non_retryable(
            "REMOTE_FILE_UNSUPPORTED",
            "当前适配器不支持受控下载",
        ))
    }
}
