use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Todo,
    InProgress,
    Completed,
}

impl ToString for TaskStatus {
    fn to_string(&self) -> String {
        match self {
            TaskStatus::Todo => "todo".to_string(),
            TaskStatus::InProgress => "in_progress".to_string(),
            TaskStatus::Completed => "completed".to_string(),
        }
    }
}

impl std::str::FromStr for TaskStatus {
    type Err = crate::error::TodoError;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "todo" => Ok(TaskStatus::Todo),
            "in_progress" => Ok(TaskStatus::InProgress),
            "completed" => Ok(TaskStatus::Completed),
            _ => Err(crate::error::TodoError::ValidationError(format!(
                "Invalid task status: {}",
                s
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub project_id: String,
    /// 所属主任务 id；为 None 表示这是一条顶层任务，非 None 表示它是子任务
    pub parent_id: Option<String>,
    pub title: String,
    pub description: Option<String>,
    pub status: TaskStatus,
    pub priority: u8,
    pub due_date: Option<String>,
    pub completed_at: Option<String>,
    /// 实际开始时间：任务首次进入「进行中」时自动打点，用于计算真实耗时
    pub started_at: Option<String>,
    pub deleted_at: Option<String>,
    pub attachments: Option<String>,
    pub time_spent: Option<i32>,
    pub sort_order: i32,
    pub created_at: String,
    pub updated_at: String,
    /// 本地乐观并发版本号：任何写操作都会 +1。
    #[serde(default)]
    pub revision: i64,
    /// 个人备注：与禅道正文分开保存，同步不会覆盖。
    #[serde(default)]
    pub personal_note: Option<String>,
    /// 已关联的禅道远端身份（列表/详情徽标用）。未关联时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<crate::models::integration::RemoteLinkInfo>,
    /// 正文真实格式：html / markdown / plain / unknown（见 services::content）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_format: Option<String>,
    /// `(content_format, description)` 的 SHA-256 指纹（内部使用，不返回给前端/AI）。
    #[serde(default, skip_serializing)]
    pub content_hash: Option<String>,
    /// 上次从远端同步落地时的正文指纹；用于判断本地是否编辑过。
    #[serde(default, skip_serializing)]
    pub last_synced_desc_hash: Option<String>,
    /// 远端正文已更新但本地也编辑过（不静默覆盖，等待显式采用/保留）。
    #[serde(default)]
    pub remote_desc_conflict: bool,
    /// 后端按 content_format 派生的干净 Markdown（仅 html/unknown 需要转换时填充，
    /// 与 MCP `wm_get_task` 同源；markdown/plain 直接使用 description）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description_markdown: Option<String>,
    /// 负责人："me" 或 Bot 名，默认 "me"
    #[serde(default = "default_assignee")]
    pub assignee: String,
    /// 来源：me / zentao / agent
    #[serde(default = "default_source")]
    pub source: String,
    /// 进度：0-100
    #[serde(default)]
    pub progress: i32,
    /// 阶段：planning / developing / testing / reviewing / waiting_owner / done
    #[serde(default)]
    pub stage: Option<String>,
    /// 外部引用（Orca item 号、PR 链接等）
    #[serde(default)]
    pub external_ref: Option<String>,
}

fn default_assignee() -> String {
    "me".to_string()
}

fn default_source() -> String {
    "me".to_string()
}

/// 区分「键没传」与「显式传了 null」：serde 默认会把两者都收成 `None`，
/// 导致前端清空字段（传 null）被当成「不修改」。这个反序列化器只在键存在时
/// 被调用（键缺失走 `default` 得到外层 `None`），所以返回的总是 `Some(...)`，
/// 内层再按 JSON 值是 null 还是具体值得到 `None`（清空）/ `Some(v)`（写入）。
///
/// 密码模块（`models/password.rs`）的可空字段沿用同一套语义，
/// 因此这里是 `pub(crate)`，全 crate 只有这一份实现。
pub(crate) fn de_nullable<'de, D, T>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

#[derive(serde::Deserialize, serde::Serialize, Default)]
pub struct TaskUpdateInput {
    pub title: Option<String>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub attachments: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub due_date: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub completed_at: Option<Option<String>>,
    /// 允许手动修正实际开始时间
    #[serde(default, deserialize_with = "de_nullable")]
    pub started_at: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub time_spent: Option<Option<i32>>,
    /// 个人备注（与远端正文分开；显式 null 表示清空）。
    #[serde(default, deserialize_with = "de_nullable")]
    pub personal_note: Option<Option<String>>,
    /// 本地写入正文时显式声明格式（markdown / plain）。缺省 markdown；
    /// 不接受 html（HTML 只能来自远端同步，避免绕过清洗注入）。
    #[serde(default)]
    pub content_format: Option<String>,
    /// 乐观并发：传入时必须与当前 revision 一致，否则返回 STALE_REVISION。
    #[serde(default)]
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub progress: Option<i32>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub stage: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub external_ref: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CreateTaskInput {
    pub title: String,
    pub project_id: Option<String>,
    pub description: Option<String>,
    pub priority: Option<u8>,
    /// 父任务 id：传了就是子任务（自动继承父任务的项目），不传就是顶层任务
    pub parent_id: Option<String>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub progress: Option<i32>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub external_ref: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskQuery {
    pub project_id: Option<String>,
    pub statuses: Option<Vec<TaskStatus>>,
    /// 创建时间下界（RFC3339，含）
    pub created_from: Option<String>,
    /// 创建时间上界（RFC3339，含）
    pub created_to: Option<String>,
    /// 完成时间下界（RFC3339，含）
    pub completed_from: Option<String>,
    /// 完成时间上界（RFC3339，含）
    pub completed_to: Option<String>,
    /// 标题关键字（模糊匹配）
    pub keyword: Option<String>,
    /// 排序字段，白名单：completed_at / started_at / created_at / due_date。
    /// 留空则用默认排序（未完成优先 + 优先级 + 录入时间）。
    pub sort_by: Option<String>,
    /// 排序方向，默认降序
    pub sort_desc: Option<bool>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    /// 包含已软删除任务（MCP 默认 false；页面视图始终 false）。
    pub include_deleted: Option<bool>,
    /// 只看某个禅道站点关联的任务。
    pub site_id: Option<String>,
    /// 只看某个远端原始状态（wait/doing/done/pause/cancel/closed...）。
    pub remote_state: Option<String>,
    /// 按负责人过滤（"me" 或 Bot 名）。
    #[serde(default)]
    pub assignee: Option<String>,
    /// 按阶段过滤。
    #[serde(default)]
    pub stage: Option<String>,
    /// 按来源过滤（me / zentao / agent）。
    #[serde(default)]
    pub source: Option<String>,
}

/// 日历格内缩略展示用的一条任务摘要（不含正文与附件）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityItem {
    pub title: String,
    pub project_id: String,
}

/// 日历用：某一天的活跃度汇总（按本地时区的自然日聚合）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyActivity {
    /// 本地日期，格式 YYYY-MM-DD
    pub date: String,
    /// 当天完成的任务数
    pub completed_count: u64,
    /// 当天创建的任务数
    pub created_count: u64,
    /// 当天完成任务的耗时合计（分钟）
    pub completed_minutes: i64,
    /// 当天完成的任务（按完成时间正序，最多若干条）
    pub completed_items: Vec<ActivityItem>,
    /// 当天创建的任务（按创建时间正序，最多若干条）
    pub created_items: Vec<ActivityItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskPage {
    pub items: Vec<Task>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
}

/// 统计页用的一个分组桶（按项目 / 按优先级）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakdownBucket {
    /// 分组键：项目 id 或优先级数值
    pub key: String,
    /// 展示名：项目名、优先级中文名等
    pub label: String,
    /// 项目色；优先级分组为 None，由前端按档位上色
    pub color: Option<String>,
    pub count: u64,
}

/// 统计页概览数据。
///
/// 只出「当前存量」的聚合；时间相关的指标（近 N 天完成数 / 耗时）由前端基于
/// `get_daily_activity` 计算，避免重复实现一套区间统计。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskStats {
    pub todo: u64,
    pub in_progress: u64,
    pub completed: u64,
    /// 未完成任务按项目分布，数量降序
    pub by_project: Vec<BreakdownBucket>,
    /// 未完成任务按优先级分布，优先级降序（高 → 无）
    pub by_priority: Vec<BreakdownBucket>,
}
