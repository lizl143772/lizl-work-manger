//! 禅道集成（站点、同步范围、远端映射、发布 outbox、操作审计）的数据模型。
//!
//! 这些结构同时被 Tauri 命令、同步服务、发布服务与应用 MCP 使用，字段命名保持
//! snake_case，直接序列化给前端与 MCP 客户端。所有远端数字 ID 都保存为字符串，
//! 避免跨站同号或 JSON 大整数精度问题。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 官方 CLI 探测结果（`zentao --version` 与离线 help 契约）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CliProbe {
    pub available: bool,
    pub version: Option<String>,
    /// 实际使用的 node/可执行文件与入口，便于诊断；不包含凭据。
    pub binary: Option<String>,
    pub entry: Option<String>,
    /// 由离线 help 证明可用的能力，例如 "task.create"、"my.tasks"。
    pub capabilities: Vec<String>,
    pub error: Option<String>,
}

/// 站点连通性探测：本地 CLI 能力与服务器版本/连通性分开表达。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SiteProbe {
    pub site_id: String,
    pub cli: CliProbe,
    /// 通过一次只读执行列表请求证明账号/站点可用；不代表所有权限。
    pub server_contact_ok: bool,
    pub execution_count: usize,
    /// 服务器版本未由 CLI 暴露时保持配置值，不假装已探测。
    pub server_version: Option<String>,
    pub error: Option<String>,
}

/// 站点配置。`profile_ref` 只是官方 CLI 的账号引用（`--profile`），
/// 本应用不保存密码；`base_url` 用于展示与打开禅道页面。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SiteConfig {
    pub id: String,
    pub provider: String,
    pub name: String,
    pub base_url: String,
    pub profile_ref: Option<String>,
    pub account: Option<String>,
    pub display_name: Option<String>,
    /// 站点时区（IANA 名或固定偏移），默认 Asia/Shanghai；用于归一化禅道日期。
    pub timezone: String,
    pub server_version: Option<String>,
    pub cli_version: Option<String>,
    pub capabilities: Vec<String>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// 设置页提交的站点 + 范围配置。站点与范围在存储层分别落表，
/// 但首轮只配置一个站点/身份/范围，所以命令层允许一次提交。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct IntegrationSiteInput {
    pub name: String,
    pub base_url: String,
    pub profile_ref: Option<String>,
    pub account: Option<String>,
    pub display_name: Option<String>,
    /// 站点时区；留空按 Asia/Shanghai。
    pub timezone: Option<String>,
    #[serde(default)]
    pub execution_ids: Vec<i64>,
    pub history_days: Option<i64>,
    pub interval_minutes: Option<i64>,
    pub enabled: Option<bool>,
}

/// 同步范围：站点 + 账号 + 指定执行 + 指派给我。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncScope {
    pub id: String,
    pub site_id: String,
    pub account: String,
    pub execution_ids: Vec<i64>,
    pub assignment_filter: String,
    pub status_filter: String,
    pub history_days: i64,
    pub interval_minutes: i64,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// 一次同步的输入。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SyncInput {
    pub site_id: Option<String>,
    pub scope_id: Option<String>,
    /// "full"（默认，重新分页扫描）或 "incremental"（仅在站点确认支持修改时间过滤时）。
    pub mode: Option<String>,
    /// MCP 写操作必须携带的空间绑定。
    pub data_space_id: Option<String>,
    pub expected_generation: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SyncOutcome {
    pub job_id: String,
    pub scope_id: String,
    pub site_id: String,
    /// running / succeeded / partial / failed
    pub state: String,
    pub mode: String,
    pub pages_done: u32,
    pub pages_total: Option<u32>,
    pub tasks_seen: u64,
    pub tasks_created: u64,
    pub tasks_updated: u64,
    pub tasks_skipped: u64,
    /// 远端终态/快照变化但本地任务未变的条数（例如暂停、取消、隐藏）。
    #[serde(default)]
    pub snapshot_updates: u64,
    /// 时间解析等问题；不会静默忽略。
    #[serde(default)]
    pub warnings: Vec<String>,
    /// 本轮按 ID 重核的已映射对象数。
    #[serde(default)]
    pub recheck_checked: u64,
    /// 因预算未在本轮重核、将在后续轮次轮转覆盖的已映射对象数。
    #[serde(default)]
    pub recheck_pending: u64,
    pub complete: bool,
    pub last_error: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub last_success_at: Option<String>,
    pub data_space_id: String,
    pub generation: u64,
}

/// 同步状态（同步中心展示）。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SyncStatus {
    pub running: bool,
    pub current_job_id: Option<String>,
    pub last_success_at: Option<String>,
    pub last_full_scan_at: Option<String>,
    pub last_error: Option<String>,
    pub last_outcome: Option<SyncOutcome>,
    pub next_poll_at: Option<String>,
    pub scope: Option<SyncScope>,
    pub site: Option<SiteConfig>,
}

/// 远端任务在本地任务上的投影（列表/详情徽标）。页面 UI 与应用 MCP 共用，
/// 来源字段取真实关联值，不能靠标题或正文推断。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteLinkInfo {
    pub site_id: String,
    pub site_name: String,
    /// 站点配置的提供方（如 "zentao"）；证明“禅道来源”，与站点显示名无关。
    pub provider: String,
    pub object_type: String,
    pub remote_id: String,
    /// 关联建立方式：imported（同步导入）/ published（本地发布）/
    /// bound（手动绑定）/ unknown（v13 之前的历史链接，无法证实，不编造）。
    pub origin: String,
    pub raw_status: Option<String>,
    /// todo / in_progress / paused / completed / cancelled / closed_done / closed_cancel / unknown
    pub remote_state: String,
    pub availability: String,
    pub web_url: Option<String>,
    pub last_synced_at: Option<String>,
}

/// 适配器返回的远端任务。字段用 Option 保留“远端没给值”和“给了空值”的区别。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RemoteTaskData {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    /// 原始状态：wait / doing / done / pause / cancel / closed ...
    pub status: String,
    pub closed_reason: Option<String>,
    pub assigned_to: Option<String>,
    pub opened_by: Option<String>,
    pub finished_by: Option<String>,
    pub closed_by: Option<String>,
    pub canceled_by: Option<String>,
    pub execution_id: Option<i64>,
    pub project_id: Option<i64>,
    pub story_id: Option<i64>,
    pub module_id: Option<i64>,
    pub task_type: Option<String>,
    /// 禅道优先级 1..4（1 最紧急），原值保留。
    pub priority: Option<i32>,
    /// 工时字段单位是小时，原值保留，不并入本地 time_spent。
    pub estimate: Option<f64>,
    pub consumed: Option<f64>,
    pub left: Option<f64>,
    pub est_started: Option<String>,
    pub deadline: Option<String>,
    pub real_started: Option<String>,
    pub finished_date: Option<String>,
    pub closed_date: Option<String>,
    pub canceled_date: Option<String>,
    pub last_edited_date: Option<String>,
    pub opened_date: Option<String>,
    pub web_url: Option<String>,
    /// 远端原始对象（脱敏后的完整快照，用于对账与展示原始字段）。
    pub raw: Value,
}

impl RemoteTaskData {
    /// 映射到本地三态。暂停仍是进行中；取消/未知终结绝不投影为完成。
    pub fn derive_state(&self) -> RemoteTaskState {
        RemoteTaskState::from_remote(&self.status, self.closed_reason.as_deref())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteTaskState {
    Todo,
    InProgress,
    Paused,
    Completed,
    Cancelled,
    ClosedDone,
    ClosedCancel,
    Unknown(String),
}

impl RemoteTaskState {
    pub fn from_remote(status: &str, closed_reason: Option<&str>) -> Self {
        let status = status.trim().to_ascii_lowercase();
        match status.as_str() {
            "wait" | "todo" => RemoteTaskState::Todo,
            "doing" | "in_progress" | "inprogress" => RemoteTaskState::InProgress,
            "pause" | "paused" => RemoteTaskState::Paused,
            "done" | "completed" => RemoteTaskState::Completed,
            "cancel" | "cancelled" | "canceled" => RemoteTaskState::Cancelled,
            "closed" => match closed_reason.map(|r| r.trim().to_ascii_lowercase()) {
                Some(r) if r == "done" => RemoteTaskState::ClosedDone,
                Some(r) if r == "cancel" || r == "cancelled" || r == "canceled" => {
                    RemoteTaskState::ClosedCancel
                }
                other => RemoteTaskState::Unknown(
                    other
                        .map(|r| format!("closed:{r}"))
                        .unwrap_or_else(|| "closed".into()),
                ),
            },
            other => RemoteTaskState::Unknown(other.to_string()),
        }
    }

    /// 本地三态投影。返回 None 表示该远端状态不导入为本地任务
    /// （取消/未知终结只保留远端链接与快照，不污染本地完成统计）。
    pub fn local_status(&self) -> Option<crate::models::task::TaskStatus> {
        use crate::models::task::TaskStatus;
        match self {
            RemoteTaskState::Todo => Some(TaskStatus::Todo),
            RemoteTaskState::InProgress | RemoteTaskState::Paused => Some(TaskStatus::InProgress),
            RemoteTaskState::Completed | RemoteTaskState::ClosedDone => Some(TaskStatus::Completed),
            RemoteTaskState::Cancelled
            | RemoteTaskState::ClosedCancel
            | RemoteTaskState::Unknown(_) => None,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            RemoteTaskState::Todo => "todo",
            RemoteTaskState::InProgress => "in_progress",
            RemoteTaskState::Paused => "paused",
            RemoteTaskState::Completed => "completed",
            RemoteTaskState::ClosedDone => "closed_done",
            RemoteTaskState::Cancelled => "cancelled",
            RemoteTaskState::ClosedCancel => "closed_cancel",
            RemoteTaskState::Unknown(_) => "unknown",
        }
    }
}

/// 适配器返回的一页远端任务。`has_more` 与 `total` 都来自远端分页元数据；
/// 缺失时调用方不能假设“这一页之后没有了”。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RemoteTaskPage {
    pub items: Vec<RemoteTaskData>,
    pub page: u32,
    pub page_size: u32,
    pub total: Option<u64>,
    pub has_more: bool,
    pub truncated: bool,
    pub raw_meta: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionInfo {
    pub id: i64,
    pub name: String,
    pub project: Option<String>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OptionItem {
    pub value: String,
    pub label: String,
}

/// 发布前置上下文。`required_fields` 来自 CLI create 契约与站点提示，
/// 不是把 props 当成可写 schema。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ZenTaoContext {
    pub site_id: String,
    pub execution_id: i64,
    pub types: Vec<OptionItem>,
    pub users: Vec<OptionItem>,
    pub stories: Vec<OptionItem>,
    pub modules: Vec<OptionItem>,
    pub required_fields: Vec<String>,
    pub capabilities: Vec<String>,
    pub warnings: Vec<String>,
    pub fetched_at: String,
}

/// 发布到禅道时明确支持的可写字段（与 CLI 0.4.4 `task create` 契约对应）。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct PublishFields {
    #[serde(alias = "type")]
    pub task_type: Option<String>,
    pub assigned_to: Option<String>,
    pub story_id: Option<i64>,
    pub module_id: Option<i64>,
    /// 禅道优先级 1..4（1 最紧急）；None 表示不发布优先级。
    pub priority: Option<i32>,
    pub estimate_hours: Option<f64>,
    pub est_started: Option<String>,
    pub deadline: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparePublishInput {
    pub task_id: String,
    pub site_id: String,
    pub execution_id: i64,
    #[serde(default)]
    pub fields: PublishFields,
    pub expected_revision: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateRemoteTaskPayload {
    pub name: String,
    pub execution_id: i64,
    pub task_type: Option<String>,
    pub assigned_to: Option<String>,
    pub est_started: Option<String>,
    pub deadline: Option<String>,
    pub priority: Option<i32>,
    pub estimate_hours: Option<f64>,
    pub module_id: Option<i64>,
    pub story_id: Option<i64>,
    pub description: Option<String>,
    pub parent_id: Option<i64>,
}

/// 发布预览：短期有效，确认时必须带回同一个 hash。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublishPreview {
    pub preview_id: String,
    pub preview_hash: String,
    pub task_id: String,
    /// 生成预览时的本地 revision；发布时必须复核，防止预览后任务被改。
    pub task_revision: i64,
    pub site_id: String,
    pub execution_id: i64,
    pub expires_at: String,
    pub missing_fields: Vec<String>,
    pub warnings: Vec<String>,
    pub required_scope: Vec<String>,
    pub normalized_payload: CreateRemoteTaskPayload,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublishInput {
    pub preview_id: String,
    pub preview_hash: String,
    pub idempotency_key: String,
    pub data_space_id: Option<String>,
    pub expected_generation: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteRef {
    pub site_id: String,
    pub remote_id: String,
    pub web_url: Option<String>,
}

/// 发布结果。status 可能是 succeeded / failed / unknown / pending。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublishResult {
    pub operation_id: String,
    pub status: String,
    pub task_id: String,
    pub remote: Option<RemoteRef>,
    pub message: String,
    pub next_action: Option<String>,
    pub retryable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BindRemoteTaskInput {
    pub task_id: String,
    pub site_id: String,
    pub remote_id: String,
    pub expected_revision: Option<i64>,
    /// 可选：把某个 unknown 的发布操作接到这次核实上。
    pub operation_id: Option<String>,
    pub data_space_id: Option<String>,
    pub expected_generation: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BindRemoteTaskResult {
    pub task_id: String,
    pub remote: RemoteRef,
    pub raw_status: Option<String>,
    pub remote_state: String,
    pub operation_id: Option<String>,
}

/// 操作记录（发布/绑定等）。MCP `wm_get_operation` 返回这个结构。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperationInfo {
    pub operation_id: String,
    pub kind: String,
    /// pending / sending / succeeded / failed / unknown
    pub status: String,
    pub task_id: Option<String>,
    pub site_id: Option<String>,
    pub remote_id: Option<String>,
    pub web_url: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub retryable: bool,
    pub next_action: Option<String>,
    pub result: Option<Value>,
    /// unknown 被人工确认“未创建”并解除的时间/操作者/原因。
    #[serde(default)]
    pub resolved_at: Option<String>,
    #[serde(default)]
    pub resolved_by: Option<String>,
    #[serde(default)]
    pub resolution_reason: Option<String>,
    /// 本操作取代的旧操作（重新发布时保留操作链）。
    #[serde(default)]
    pub supersedes_operation_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// 人工确认 unknown 发布操作“未创建”并解除。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolveUnknownOperationInput {
    pub operation_id: String,
    /// MCP 写操作必须携带；Tauri 页面可省略并使用当前空间。
    pub data_space_id: Option<String>,
    pub expected_generation: Option<u64>,
    /// 可选：同时校验任务 revision，避免误解其他任务的操作。
    pub expected_revision: Option<i64>,
    /// 必须明确确认已核查、远端未创建。
    pub confirmed_not_created: bool,
    pub reason: String,
    /// 操作者标识（页面/客户端），用于审计。
    pub actor: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolveUnknownOperationResult {
    pub operation: OperationInfo,
    pub task_id: String,
    pub status: String,
    pub next_action: String,
}

/// 站点 + 范围的整体配置（设置页一次读取）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IntegrationConfig {
    pub sites: Vec<SiteConfig>,
    pub scopes: Vec<SyncScope>,
    pub probe: Option<CliProbe>,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct IntegrationSummary {
    pub site_count: u64,
    pub linked_task_count: u64,
    pub last_success_at: Option<String>,
    pub last_error: Option<String>,
}

/// MCP 写权限按用途分开，默认全关。旧版单一 `allow_write` 不能迁移成
/// “允许所有远端写”。
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct McpPermissions {
    #[serde(default)]
    pub tasks_write_local: bool,
    #[serde(default)]
    pub sync_run: bool,
    #[serde(default)]
    pub zentao_publish: bool,
    #[serde(default)]
    pub resolve_unknown: bool,
}

impl McpPermissions {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn any(&self) -> bool {
        self.tasks_write_local || self.sync_run || self.zentao_publish || self.resolve_unknown
    }
}

/// 远端附件缓存元数据（DB 与页面/MCP 元数据共用）。
///
/// 只记录可安全外露的元数据：不包含 token/cookie、远端服务器绝对路径或凭据。
/// `cache_key` 是应用自己生成的不透明文件名，绝不采用远端路径。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteFileCacheRecord {
    pub site_id: String,
    pub file_id: String,
    pub local_task_id: Option<String>,
    pub object_type: Option<String>,
    pub object_id: Option<String>,
    pub mime: String,
    pub size_bytes: u64,
    pub sha256: String,
    /// 不透明缓存文件名（相对 `cache_root/<space_id>/<site_id>/`）。
    pub cache_key: String,
    /// 目前固定为 `zentao`。
    pub source: String,
    /// `cached`。
    pub read_state: String,
    /// 抓取时校验过的站点 `scheme://host:port`；站点改址后旧缓存视为失效。
    pub site_origin: String,
    /// 抓取时实际使用的 profile 完整标识（`account@normalizedServer`，不含 token）。
    #[serde(default)]
    pub principal_key: Option<String>,
    /// 抓取时实际使用的账号（脱敏展示/排障用；不含 token）。
    #[serde(default)]
    pub principal_account: Option<String>,
    pub fetched_at: String,
    pub expires_at: Option<String>,
    pub last_verified_at: Option<String>,
}

/// MCP 暴露的应用信息。刻意不返回完整私人路径或任何凭据。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AppInfo {
    pub app_mode: String,
    pub data_space_id: String,
    pub generation: u64,
    pub schema_version: i32,
    pub version: String,
    pub db_file_name: Option<String>,
    pub sync: SyncStatus,
    pub integration: IntegrationSummary,
    pub mcp_enabled: bool,
    pub permissions: McpPermissions,
    pub capabilities: Vec<String>,
}
