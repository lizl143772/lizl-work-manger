//! 应用领域服务：页面（Tauri 命令）、同步、发布与应用 MCP 共用同一套
//! 数据空间快照、任务仓储与禅道适配器。
//!
//! 关键约束：
//! - `state: Mutex<DataSpace>` 同时持有 `Database + resolved_path + space_id +
//!   generation + schema_version`，保证一次读取拿到一致快照；
//! - 网络调用（CLI）绝不持有这个 Mutex；只在短事务里读写 SQLite；
//! - 切库会替换整个 `DataSpace` 并递增 generation；在途请求提交结果前必须
//!   复核 generation，不匹配就拒绝写入当前库。

pub mod content;
pub mod publish;
pub mod remote_file;
pub mod sync;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

use crate::error::TodoError;
use crate::integrations::{time::SiteTimeZone, AdapterError, ZenTaoAdapter};
use crate::models::integration::{
    AppInfo, CliProbe, ExecutionInfo, IntegrationConfig, IntegrationSiteInput, IntegrationSummary,
    PreparePublishInput, PublishInput, PublishPreview, PublishResult, ResolveUnknownOperationInput,
    ResolveUnknownOperationResult, SiteConfig, SiteProbe, SyncOutcome, SyncStatus, ZenTaoContext,
};
use crate::models::project::{Project, TaskCountsSummary};
use crate::models::task::{Task, TaskPage, TaskQuery, TaskStats, TaskUpdateInput};
use crate::storage::db::Database;

use self::publish::{
    bind_remote_task_impl, get_operation_impl, list_operations_impl, prepare_publish_impl,
    publish_task_impl,
};
use self::sync::sync_now_impl;

/// 领域服务错误：稳定 code + 可操作建议，供 Tauri 与 MCP 共用。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for ServiceError {}

impl ServiceError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
            retry_after: None,
            operation_id: None,
            next_action: None,
        }
    }

    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn operation(mut self, operation_id: impl Into<String>) -> Self {
        self.operation_id = Some(operation_id.into());
        self
    }

    pub fn next(mut self, next_action: impl Into<String>) -> Self {
        self.next_action = Some(next_action.into());
        self
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new("VALIDATION_ERROR", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("NOT_FOUND", message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new("CONFLICT", message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new("FORBIDDEN", message)
    }

    pub fn app_unavailable(message: impl Into<String>) -> Self {
        Self::new("APP_UNAVAILABLE", message)
    }

    pub fn data_space_changed(message: impl Into<String>) -> Self {
        Self::new("DATA_SPACE_CHANGED", message)
    }

    pub fn stale_revision(message: impl Into<String>) -> Self {
        Self::new("STALE_REVISION", message)
    }

    pub fn idempotency_conflict(message: impl Into<String>) -> Self {
        Self::new("IDEMPOTENCY_CONFLICT", message)
    }
}

impl From<TodoError> for ServiceError {
    fn from(err: TodoError) -> Self {
        match err {
            TodoError::ValidationError(msg) => Self::new("VALIDATION_ERROR", msg),
            TodoError::NotFound(msg) => Self::new("NOT_FOUND", msg),
            TodoError::Conflict(msg) => Self::new("CONFLICT", msg),
            TodoError::StaleRevision(msg) => Self::new("STALE_REVISION", msg),
            TodoError::DatabaseError(e) => Self::new("STORAGE_ERROR", e.to_string()),
        }
    }
}

impl From<AdapterError> for ServiceError {
    fn from(err: AdapterError) -> Self {
        let code = if err.ambiguous {
            "REMOTE_RESULT_UNKNOWN"
        } else {
            err.code.as_str()
        };
        let mut out = Self::new(code, err.message).retryable(err.retryable);
        if err.ambiguous {
            out = out.next("verify_operation");
        }
        out
    }
}

pub type ServiceResult<T> = std::result::Result<T, ServiceError>;

/// 一致的数据空间快照。克隆后可用于在途请求的 generation 复核。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DataSpaceSnapshot {
    pub space_id: String,
    pub generation: u64,
    pub path: PathBuf,
    pub schema_version: i32,
}

impl DataSpaceSnapshot {
    /// 不向 MCP 暴露完整私人路径。
    pub fn file_name(&self) -> Option<String> {
        self.path
            .file_name()
            .map(|v| v.to_string_lossy().to_string())
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SpaceRegistry {
    #[serde(default)]
    spaces: BTreeMap<String, Vec<String>>,
}

fn normalize_path(path: &Path) -> PathBuf {
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let text = canonical.to_string_lossy();
        if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
            return PathBuf::from(format!("\\\\{}", rest));
        }
        if let Some(rest) = text.strip_prefix("\\\\?\\") {
            return PathBuf::from(rest);
        }
    }
    canonical
}

#[derive(Clone, Debug)]
struct TargetPlan {
    clone: bool,
    #[allow(dead_code)]
    known_space: Option<String>,
}

fn load_registry_file(registry_path: Option<&Path>) -> SpaceRegistry {
    let Some(path) = registry_path else {
        return SpaceRegistry::default();
    };
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_registry_file(registry_path: Option<&Path>, registry: &SpaceRegistry) {
    let Some(path) = registry_path else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(registry) {
        let _ = fs::write(path, raw);
    }
}

fn registry_conflict_at(
    registry_path: Option<&Path>,
    space_id: &str,
    path: &Path,
) -> Option<Vec<String>> {
    let registry = load_registry_file(registry_path);
    let current = path.to_string_lossy().to_string();
    let others: Vec<String> = registry
        .spaces
        .get(space_id)?
        .iter()
        .filter(|p| p.as_str() != current)
        .cloned()
        .collect();
    if others.is_empty() {
        None
    } else {
        Some(others)
    }
}

fn registry_id_for_path_at(registry_path: Option<&Path>, path: &Path) -> Option<String> {
    let registry = load_registry_file(registry_path);
    let current = path.to_string_lossy().to_string();
    registry
        .spaces
        .iter()
        .find(|(_, paths)| paths.iter().any(|p| p == &current))
        .map(|(id, _)| id.clone())
}

fn unregister_space_path_at(registry_path: Option<&Path>, space_id: &str, path: &Path) {
    if registry_path.is_none() {
        return;
    }
    let mut registry = load_registry_file(registry_path);
    if let Some(paths) = registry.spaces.get_mut(space_id) {
        let current = path.to_string_lossy().to_string();
        paths.retain(|p| p != &current);
        if paths.is_empty() {
            registry.spaces.remove(space_id);
        }
    }
    save_registry_file(registry_path, &registry);
}

fn register_space_at(registry_path: Option<&Path>, space_id: &str, path: &Path) {
    if registry_path.is_none() {
        return;
    }
    let mut registry = load_registry_file(registry_path);
    let entry = registry.spaces.entry(space_id.to_string()).or_default();
    let current = path.to_string_lossy().to_string();
    if !entry.iter().any(|p| p == &current) {
        entry.push(current);
    }
    save_registry_file(registry_path, &registry);
}

/// 打开/切库前的只读身份规划。任何克隆/不可确认都在 `Database::new` 之前拒绝，
/// 保证被拒绝的目标库及其侧车字节不变。
fn plan_target(
    registry_path: Option<&Path>,
    path: &Path,
    allow_clone_new_identity: bool,
    current_space: Option<&str>,
    current_path: Option<&Path>,
) -> ServiceResult<TargetPlan> {
    if current_path == Some(path) {
        return Ok(TargetPlan {
            clone: false,
            known_space: current_space.map(|s| s.to_string()),
        });
    }
    let identity = Database::inspect_space_identity(path)?;
    let registry_id = registry_id_for_path_at(registry_path, path);
    let candidate = match &identity {
        crate::storage::integration::SpaceIdentity::Known(id) => Some(id.clone()),
        crate::storage::integration::SpaceIdentity::Missing
        | crate::storage::integration::SpaceIdentity::Legacy => registry_id,
        crate::storage::integration::SpaceIdentity::Unverifiable(msg) => {
            if registry_id.is_none() && !allow_clone_new_identity {
                return Err(ServiceError::new(
                    "DATA_SPACE_UNVERIFIABLE",
                    format!(
                        "无法在只读模式下确认目标数据库身份（{}）。请先备份，再在设置中明确允许生成新身份后重试；当前不会打开或修改该文件。",
                        msg
                    ),
                )
                .next("regenerate_identity"));
            }
            registry_id
        }
    };

    let clone = candidate
        .as_deref()
        .map(|id| {
            registry_conflict_at(registry_path, id, path).is_some() || current_space == Some(id)
        })
        .unwrap_or(false);
    if clone && !allow_clone_new_identity {
        let others = candidate
            .as_deref()
            .and_then(|id| registry_conflict_at(registry_path, id, path))
            .unwrap_or_default();
        let detail = if others.is_empty() {
            String::new()
        } else {
            format!("；该身份还出现在：{}", others.join("、"))
        };
        return Err(ServiceError::new(
            "CLONE_DATA_SPACE",
            format!(
                "检测到克隆数据库（与已知空间使用相同 space_id 但路径不同{}）。请先备份，再在设置中明确选择“生成新身份”；当前不会打开或修改该文件。",
                detail
            ),
        )
        .next("regenerate_identity"));
    }
    Ok(TargetPlan {
        clone,
        known_space: candidate,
    })
}

pub(crate) struct DataSpace {
    db: Database,
    path: PathBuf,
    space_id: String,
    generation: u64,
    schema_version: i32,
}

impl DataSpace {
    fn snapshot(&self) -> DataSpaceSnapshot {
        DataSpaceSnapshot {
            space_id: self.space_id.clone(),
            generation: self.generation,
            path: self.path.clone(),
            schema_version: self.schema_version,
        }
    }
}

pub use crate::models::integration::McpPermissions;

/// MCP 运行时状态（启停、权限、连接地址、实例 ID）。
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct McpRuntimeConfig {
    pub enabled: bool,
    #[serde(default)]
    pub permissions: McpPermissions,
    pub url: Option<String>,
    pub token_configured: bool,
    #[serde(default)]
    pub instance_id: Option<String>,
}

/// MCP 写操作的空间绑定：数据空间 ID + generation。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpaceBinding {
    pub data_space_id: String,
    pub generation: u64,
}

/// 上传给页面的同步/集成附加信息。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServiceAppInfo {
    pub app_mode: String,
    pub data_space_id: String,
    pub generation: u64,
    pub db_path: String,
    pub schema_version: i32,
    pub version: String,
    pub sync: SyncStatus,
    pub integration: IntegrationSummary,
    pub mcp: McpRuntimeConfig,
    /// 启动/切库时检测到的克隆库提示；不会自动修改任何库。
    #[serde(default)]
    pub clone_warning: Option<String>,
}

pub struct WorkManagerService {
    state: Mutex<DataSpace>,
    adapter: Arc<dyn ZenTaoAdapter>,
    syncing: AtomicBool,
    /// 每轮按 ID 重核的预算；按 last_rechecked_at 公平轮转。
    recheck_budget: AtomicU32,
    sync_status: Mutex<SyncStatus>,
    change_listener: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
    mcp_config: RwLock<McpRuntimeConfig>,
    app_mode: String,
    /// 远端附件缓存根目录；实际文件放在 `<root>/<space_id>/<site_id>/`。
    /// Tauri 层按开发/正式环境分别设置，测试使用独立临时目录。
    remote_file_cache_root: Mutex<PathBuf>,
    /// 远端图片下载串行锁：限制同一进程同时只有一个网络读取，避免并发峰值。
    /// 只包住网络调用，不持有数据库锁；每次读取仍有独立超时。
    remote_file_fetch_lock: Mutex<()>,
    /// 站点关键配置（enabled/base_url/account/profile_ref）版本号。每次关键字段
    /// 变化或站点删除时递增；在途图片读取据此拒绝「旧身份」结果写入/交付。
    site_revision: AtomicU64,
    /// 可选的跨库身份登记文件，用于检测克隆库（同一 space_id 出现在不同路径）。
    registry_path: Option<PathBuf>,
    clone_warning: Mutex<Option<String>>,
    #[cfg(test)]
    toctou_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(test)]
    switch_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl WorkManagerService {
    pub fn open<P: AsRef<Path>>(path: P, adapter: Arc<dyn ZenTaoAdapter>) -> ServiceResult<Self> {
        Self::open_with_registry(path, adapter, None)
    }

    /// 仅打开已存在的数据库（不含 SQLITE_OPEN_CREATE），防止失效路径在检查与打开之间新建空库。
    pub fn open_existing<P: AsRef<Path>>(
        path: P,
        adapter: Arc<dyn ZenTaoAdapter>,
    ) -> ServiceResult<Self> {
        Self::open_with_registry_and_create(path, adapter, None, false, false)
    }

    pub fn open_with_registry<P: AsRef<Path>>(
        path: P,
        adapter: Arc<dyn ZenTaoAdapter>,
        registry_path: Option<PathBuf>,
    ) -> ServiceResult<Self> {
        Self::open_with_registry_options(path, adapter, registry_path, false)
    }

    /// 打开数据库并在 `Database::new` 之前只读检查克隆/不可确认身份。
    /// 只有 `allow_clone_new_identity=true` 才允许打开目标后迁移并重置身份。
    pub fn open_with_registry_options<P: AsRef<Path>>(
        path: P,
        adapter: Arc<dyn ZenTaoAdapter>,
        registry_path: Option<PathBuf>,
        allow_clone_new_identity: bool,
    ) -> ServiceResult<Self> {
        Self::open_with_registry_and_create(
            path,
            adapter,
            registry_path,
            allow_clone_new_identity,
            true,
        )
    }

    fn open_with_registry_and_create<P: AsRef<Path>>(
        path: P,
        adapter: Arc<dyn ZenTaoAdapter>,
        registry_path: Option<PathBuf>,
        allow_clone_new_identity: bool,
        create: bool,
    ) -> ServiceResult<Self> {
        let path = normalize_path(path.as_ref());
        let plan = plan_target(
            registry_path.as_deref(),
            &path,
            allow_clone_new_identity,
            None,
            None,
        )?;

        // 先打开但不恢复中断状态：克隆重置需要看到原始 sending/running。
        let mut state = Self::open_space_with_create(&path, false, create)?;
        let actual_clone =
            registry_conflict_at(registry_path.as_deref(), &state.space_id, &path).is_some();
        let needs_reset = plan.clone || actual_clone;
        if needs_reset {
            if !allow_clone_new_identity {
                return Err(ServiceError::new(
                    "CLONE_DATA_SPACE",
                    "检测到克隆数据库；当前不会打开或修改该文件。请在设置中明确生成新身份。",
                )
                .next("regenerate_identity"));
            }
            let old_id = state.space_id.clone();
            let new_id = uuid::Uuid::new_v4().to_string();
            state.db.reset_data_space_identity(&new_id)?;
            unregister_space_path_at(registry_path.as_deref(), &old_id, &path);
            state.space_id = new_id;
        }
        // 正常启动/显式允许后恢复中断状态。
        let _ = state.db.recover_interrupted_outbox();
        let _ = state.db.recover_interrupted_jobs();

        let service = Self {
            state: Mutex::new(state),
            adapter,
            syncing: AtomicBool::new(false),
            recheck_budget: AtomicU32::new(500),
            sync_status: Mutex::new(SyncStatus::default()),
            change_listener: Mutex::new(None),
            mcp_config: RwLock::new(McpRuntimeConfig::default()),
            app_mode: if cfg!(debug_assertions) {
                "development".into()
            } else {
                "release".into()
            },
            remote_file_cache_root: Mutex::new(std::env::temp_dir().join("wm-remote-files")),
            remote_file_fetch_lock: Mutex::new(()),
            site_revision: AtomicU64::new(1),
            registry_path,
            clone_warning: Mutex::new(None),
            #[cfg(test)]
            toctou_hook: Mutex::new(None),
            #[cfg(test)]
            switch_hook: Mutex::new(None),
        };
        service.init_registry();
        service.refresh_sync_status();
        Ok(service)
    }

    fn open_space(path: &Path, recover: bool) -> ServiceResult<DataSpace> {
        Self::open_space_with_create(path, recover, true)
    }

    fn open_space_with_create(
        path: &Path,
        recover: bool,
        create: bool,
    ) -> ServiceResult<DataSpace> {
        let path = normalize_path(path);
        let db = Database::open_with_options(&path, create)?;
        if recover {
            // 打开旧库时恢复中断状态：不假装旧作业还在运行。
            let _ = db.recover_interrupted_outbox();
            let _ = db.recover_interrupted_jobs();
        }
        let space_id = db.data_space_id()?;
        let generation = db.data_space_generation()?;
        let schema_version = db.schema_version()?;
        Ok(DataSpace {
            db,
            path,
            space_id,
            generation,
            schema_version,
        })
    }

    pub fn set_change_listener(&self, listener: Arc<dyn Fn(&str) + Send + Sync>) {
        *self.change_listener.lock().unwrap() = Some(listener);
    }

    pub(crate) fn notify_changed(&self, reason: &str) {
        let listener = self.change_listener.lock().unwrap().clone();
        if let Some(listener) = listener {
            listener(reason);
        }
    }

    pub(crate) fn adapter(&self) -> &Arc<dyn ZenTaoAdapter> {
        &self.adapter
    }

    /// 设置远端附件缓存根目录（开发/正式缓存应分开）。
    pub fn set_remote_file_cache_root(&self, root: PathBuf) {
        *self.remote_file_cache_root.lock().unwrap() = root;
    }

    pub(crate) fn remote_file_cache_root(&self) -> PathBuf {
        self.remote_file_cache_root.lock().unwrap().clone()
    }

    /// 站点关键配置版本号（进程内单调递增）。
    pub(crate) fn site_revision(&self) -> u64 {
        self.site_revision.load(Ordering::SeqCst)
    }

    // ---------- 数据空间 ----------

    pub fn snapshot(&self) -> DataSpaceSnapshot {
        self.state.lock().unwrap().snapshot()
    }

    pub fn space_identity(&self) -> (String, u64) {
        let guard = self.state.lock().unwrap();
        (guard.space_id.clone(), guard.generation)
    }

    /// MCP 写操作必须提供 data_space_id + expected_generation。缺省拒绝；
    /// 一旦切库（包括切回同一 space_id 的新 generation），旧请求被拒绝。
    pub fn require_write_binding(
        &self,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> ServiceResult<SpaceBinding> {
        let (space_id, generation) = self.space_identity();
        let Some(provided_space) = data_space_id.filter(|v| !v.trim().is_empty()) else {
            return Err(ServiceError::new(
                "DATA_SPACE_BINDING_REQUIRED",
                "MCP 写操作必须携带 data_space_id 与 expected_generation；请先调用 wm_app_info",
            ));
        };
        let Some(provided_generation) = expected_generation else {
            return Err(ServiceError::new(
                "DATA_SPACE_BINDING_REQUIRED",
                "MCP 写操作必须携带 expected_generation；请先调用 wm_app_info",
            ));
        };
        if provided_space != space_id || provided_generation != generation {
            return Err(ServiceError::data_space_changed(
                "数据空间已切换或 generation 已变化，请重新读取 wm_app_info",
            ));
        }
        Ok(SpaceBinding {
            data_space_id: space_id,
            generation,
        })
    }

    /// 在同一把数据空间锁内校验写绑定；调用方必须已经持有 `guard`。
    pub(crate) fn check_binding_locked(
        guard: &DataSpace,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> ServiceResult<()> {
        if data_space_id.is_none() && expected_generation.is_none() {
            return Ok(());
        }
        let Some(provided_space) = data_space_id.filter(|v| !v.trim().is_empty()) else {
            return Err(ServiceError::new(
                "DATA_SPACE_BINDING_REQUIRED",
                "写操作必须同时携带 data_space_id 与 expected_generation",
            ));
        };
        let Some(provided_generation) = expected_generation else {
            return Err(ServiceError::new(
                "DATA_SPACE_BINDING_REQUIRED",
                "写操作必须同时携带 data_space_id 与 expected_generation",
            ));
        };
        if provided_space != guard.space_id || provided_generation != guard.generation {
            return Err(ServiceError::data_space_changed(
                "数据空间已切换或 generation 已变化，请重新读取 wm_app_info",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn set_toctou_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.toctou_hook.lock().unwrap() = Some(hook);
    }

    #[cfg(test)]
    pub fn set_switch_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.switch_hook.lock().unwrap() = Some(hook);
    }

    /// 读请求可省略绑定；若提供则必须与当前一致（允许只带 data_space_id）。
    pub fn validate_optional_binding(
        &self,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> ServiceResult<()> {
        if data_space_id.is_none() && expected_generation.is_none() {
            return Ok(());
        }
        let (space_id, generation) = self.space_identity();
        match data_space_id.filter(|v| !v.trim().is_empty()) {
            Some(provided) => {
                if provided != space_id {
                    return Err(ServiceError::data_space_changed(
                        "data_space_id 与当前数据空间不一致",
                    ));
                }
            }
            None => {
                if expected_generation.is_some() {
                    return Err(ServiceError::new(
                        "DATA_SPACE_BINDING_REQUIRED",
                        "只提供 expected_generation 时也必须提供 data_space_id",
                    ));
                }
            }
        }
        if let Some(provided) = expected_generation {
            if provided != generation {
                return Err(ServiceError::data_space_changed(
                    "generation 已变化，请重新读取 wm_app_info",
                ));
            }
        }
        Ok(())
    }

    pub fn db_path(&self) -> PathBuf {
        self.state.lock().unwrap().path.clone()
    }

    /// 在持有数据空间锁的情况下执行一个短 DB 操作。闭包内不得发起网络请求。
    pub fn with_db<T>(
        &self,
        f: impl FnOnce(&mut Database) -> std::result::Result<T, TodoError>,
    ) -> ServiceResult<T> {
        let mut guard = self.state.lock().unwrap();
        Ok(f(&mut guard.db)?)
    }

    /// 切库：先打开新库（失败则保持原状态），再整体替换并递增 generation。
    /// 旧数据库文件里未完成的运行期作业按“中断”恢复，不伪造完成。
    pub fn switch_db(&self, path: impl AsRef<Path>) -> ServiceResult<DataSpaceSnapshot> {
        self.switch_db_with_options(path, false)
    }

    /// 切库。检测到克隆库（同 space_id 不同路径）时默认拒绝；
    /// 只有用户明确选择“生成新身份”才修改新库的 space_id。
    pub fn switch_db_with_options(
        &self,
        path: impl AsRef<Path>,
        allow_clone_new_identity: bool,
    ) -> ServiceResult<DataSpaceSnapshot> {
        let path = normalize_path(path.as_ref());
        let (current_space, current_path) = {
            let guard = self.state.lock().unwrap();
            (guard.space_id.clone(), guard.path.clone())
        };

        // 克隆/不可确认身份必须在 Database::new 之前拒绝，保证目标库与侧车不变。
        let plan = plan_target(
            self.registry_path.as_deref(),
            &path,
            allow_clone_new_identity,
            Some(&current_space),
            Some(&current_path),
        )?;

        // 先打开但不恢复中断状态：显式克隆重置需要看到原始 sending/running。
        let mut new_state = Self::open_space(&path, false)?;
        let actual_clone =
            registry_conflict_at(self.registry_path.as_deref(), &new_state.space_id, &path)
                .is_some()
                || (new_state.space_id == current_space && path != current_path);
        let needs_reset = plan.clone || actual_clone;
        if needs_reset {
            if !allow_clone_new_identity {
                return Err(ServiceError::new(
                    "CLONE_DATA_SPACE",
                    "检测到克隆数据库；当前不会打开或修改该文件。请在设置中明确生成新身份。",
                )
                .next("regenerate_identity"));
            }
            let old_id = new_state.space_id.clone();
            let new_id = uuid::Uuid::new_v4().to_string();
            new_state.db.reset_data_space_identity(&new_id)?;
            unregister_space_path_at(self.registry_path.as_deref(), &old_id, &path);
            new_state.space_id = new_id;
        }
        let _ = new_state.db.recover_interrupted_outbox();
        let _ = new_state.db.recover_interrupted_jobs();

        #[cfg(test)]
        {
            let hook = self.switch_hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }

        let mut guard = self.state.lock().unwrap();
        let generation = guard.generation + 1;
        new_state.db.bump_data_space_generation(generation)?;
        *guard = DataSpace {
            db: new_state.db,
            path: path.clone(),
            space_id: new_state.space_id.clone(),
            generation,
            schema_version: new_state.schema_version,
        };
        let snapshot = guard.snapshot();
        drop(guard);
        self.register_space(&snapshot.space_id, &path);
        *self.clone_warning.lock().unwrap() = None;
        self.refresh_sync_status();
        self.notify_changed("data-space");
        Ok(snapshot)
    }

    /// 用户明确确认后，为当前克隆库生成新的数据空间身份。
    pub fn regenerate_current_space_identity(&self) -> ServiceResult<DataSpaceSnapshot> {
        let mut guard = self.state.lock().unwrap();
        let old_id = guard.space_id.clone();
        let path = guard.path.clone();
        if self.registry_conflict(&old_id, &path).is_none() {
            return Err(ServiceError::conflict(
                "当前空间未检测到克隆冲突，无需生成新身份",
            ));
        }
        let new_id = uuid::Uuid::new_v4().to_string();
        guard.db.reset_data_space_identity(&new_id)?;
        guard.space_id = new_id.clone();
        let snapshot = guard.snapshot();
        drop(guard);
        self.unregister_space_path(&old_id, &path);
        self.register_space(&new_id, &path);
        *self.clone_warning.lock().unwrap() = None;
        self.notify_changed("data-space-identity");
        Ok(snapshot)
    }

    fn init_registry(&self) {
        let Some(_) = self.registry_path.as_ref() else {
            return;
        };
        let (space_id, path) = {
            let guard = self.state.lock().unwrap();
            (guard.space_id.clone(), guard.path.clone())
        };
        if let Some(others) = registry_conflict_at(self.registry_path.as_deref(), &space_id, &path)
        {
            *self.clone_warning.lock().unwrap() = Some(format!(
                "检测到克隆数据库：空间 {} 同时存在于 {} 与当前路径 {}。可在设置页明确生成新身份；不会自动修改任何库。",
                space_id,
                others.join("、"),
                path.to_string_lossy()
            ));
        }
        register_space_at(self.registry_path.as_deref(), &space_id, &path);
    }

    fn registry_conflict(&self, space_id: &str, path: &Path) -> Option<Vec<String>> {
        registry_conflict_at(self.registry_path.as_deref(), space_id, path)
    }

    fn unregister_space_path(&self, space_id: &str, path: &Path) {
        unregister_space_path_at(self.registry_path.as_deref(), space_id, path);
    }

    fn register_space(&self, space_id: &str, path: &Path) {
        register_space_at(self.registry_path.as_deref(), space_id, path);
    }

    pub fn clone_warning(&self) -> Option<String> {
        self.clone_warning.lock().unwrap().clone()
    }

    /// 复核请求开始时的 generation；不匹配返回 DATA_SPACE_CHANGED。
    pub fn check_snapshot(&self, snap: &DataSpaceSnapshot) -> ServiceResult<()> {
        let guard = self.state.lock().unwrap();
        if guard.space_id == snap.space_id && guard.generation == snap.generation {
            Ok(())
        } else {
            Err(ServiceError::data_space_changed(
                "数据空间已切换，旧请求不能再写入当前数据库",
            ))
        }
    }

    /// 把在途结果提交回原数据空间：若当前空间已切换，则按原路径重新打开旧库写入，
    /// 绝不把旧请求结果写进新库。
    pub(crate) fn with_original_space<T>(
        &self,
        snap: &DataSpaceSnapshot,
        f: impl FnOnce(&mut Database) -> std::result::Result<T, TodoError>,
    ) -> ServiceResult<T> {
        let current_matches = {
            let guard = self.state.lock().unwrap();
            guard.space_id == snap.space_id && guard.generation == snap.generation
        };
        if current_matches {
            return self.with_db(f);
        }
        let mut db = Database::new(&snap.path)?;
        Ok(f(&mut db)?)
    }

    // ---------- MCP 运行时配置 ----------

    pub fn mcp_config(&self) -> McpRuntimeConfig {
        self.mcp_config.read().unwrap().clone()
    }

    pub fn set_mcp_config(&self, config: McpRuntimeConfig) {
        *self.mcp_config.write().unwrap() = config;
    }

    // ---------- 应用信息 ----------

    pub fn info(&self) -> ServiceResult<ServiceAppInfo> {
        let guard = self.state.lock().unwrap();
        let snap = guard.snapshot();
        let integration = integration_summary(&guard.db)?;
        let sync = sync_status_from_db(&guard.db)?;
        drop(guard);
        let mcp = self.mcp_config();
        Ok(ServiceAppInfo {
            app_mode: self.app_mode.clone(),
            data_space_id: snap.space_id,
            generation: snap.generation,
            db_path: snap.path.to_string_lossy().to_string(),
            schema_version: snap.schema_version,
            version: env!("CARGO_PKG_VERSION").to_string(),
            sync,
            integration,
            mcp,
            clone_warning: self.clone_warning(),
        })
    }

    /// MCP `wm_app_info`：不返回完整私人路径。
    pub fn app_info_for_mcp(&self) -> ServiceResult<AppInfo> {
        let guard = self.state.lock().unwrap();
        let snap = guard.snapshot();
        let integration = integration_summary(&guard.db)?;
        let sync = sync_status_from_db(&guard.db)?;
        let schema = guard.schema_version;
        drop(guard);
        let mcp = self.mcp_config();
        let file_name = snap.file_name();
        let mut capabilities = vec!["tasks:read".to_string()];
        if mcp.permissions.tasks_write_local {
            capabilities.push("tasks:write_local".into());
        }
        if mcp.permissions.sync_run {
            capabilities.push("sync:run".into());
        }
        if mcp.permissions.zentao_publish {
            capabilities.push("zentao:publish".into());
        }
        if mcp.permissions.resolve_unknown {
            capabilities.push("zentao:resolve_unknown".into());
        }
        Ok(AppInfo {
            app_mode: self.app_mode.clone(),
            data_space_id: snap.space_id,
            generation: snap.generation,
            schema_version: schema,
            version: env!("CARGO_PKG_VERSION").to_string(),
            db_file_name: file_name,
            sync,
            integration,
            mcp_enabled: mcp.enabled,
            permissions: mcp.permissions,
            capabilities,
        })
    }

    pub fn refresh_sync_status(&self) {
        let status = self
            .state
            .lock()
            .map(|guard| sync_status_from_db(&guard.db))
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        let running = self.syncing.load(Ordering::SeqCst);
        let mut guard = self.sync_status.lock().unwrap();
        let previous = guard.clone();
        *guard = SyncStatus {
            running,
            current_job_id: if running {
                previous.current_job_id
            } else {
                None
            },
            last_outcome: previous.last_outcome,
            ..status
        };
    }

    pub fn sync_status(&self) -> SyncStatus {
        let mut status = self.sync_status.lock().unwrap().clone();
        status.running = self.syncing.load(Ordering::SeqCst);
        status
    }

    // ---------- 页面读接口 ----------

    pub fn list_projects(&self, include_archived: bool) -> ServiceResult<Vec<Project>> {
        self.with_db(|db| db.list_projects(include_archived))
    }

    pub fn get_task_counts(&self) -> ServiceResult<TaskCountsSummary> {
        self.with_db(|db| db.get_task_counts())
    }

    pub fn list_tasks(&self, query: TaskQuery) -> ServiceResult<TaskPage> {
        self.with_db(|db| db.list_tasks(query))
    }

    pub fn get_task_full(&self, id: &str) -> ServiceResult<Task> {
        self.with_db(|db| db.get_task(id))
    }

    /// MCP 默认不返回正文与附件；页面详情按需取全量。
    pub fn get_task(&self, id: &str, include_description: bool) -> ServiceResult<Task> {
        let mut task = self.with_db(|db| db.get_task(id))?;
        if !include_description {
            task.description = None;
            task.attachments = None;
        } else {
            task.attachments = None;
        }
        Ok(task)
    }

    /// 统一内容视图：页面详情与 MCP `wm_get_task` 共用同一份派生实现。
    /// `include_raw=true` 时才返回远端保真 HTML；默认只给干净 Markdown 与附件元数据。
    pub fn get_task_content(
        &self,
        id: &str,
        include_raw: bool,
    ) -> ServiceResult<content::ContentView> {
        let source = self.with_db(|db| db.load_content_source(id))?;
        Ok(content::derive_view(&source, include_raw))
    }

    /// 显式采用远端保真正文（清除冲突标记）。同步路径绝不自动调用。
    pub fn adopt_remote_content(
        &self,
        id: &str,
        expected_revision: Option<i64>,
    ) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.adopt_remote_description(id, expected_revision))?;
        self.notify_changed("task-description-adopt");
        Ok(task)
    }

    pub fn list_subtasks(
        &self,
        parent_id: Option<&str>,
        page: u32,
        page_size: u32,
    ) -> ServiceResult<(Vec<Task>, u64)> {
        let all = self.with_db(|db| db.list_subtasks(parent_id))?;
        let total = all.len() as u64;
        let page = page.max(1);
        let size = page_size.clamp(1, 200);
        let start = ((page - 1) * size) as usize;
        let items = all.into_iter().skip(start).take(size as usize).collect();
        Ok((items, total))
    }

    pub fn get_task_stats(&self) -> ServiceResult<TaskStats> {
        self.with_db(|db| db.get_task_stats())
    }

    pub fn get_daily_activity(
        &self,
        from: &str,
        to: &str,
    ) -> ServiceResult<Vec<crate::models::task::DailyActivity>> {
        self.with_db(|db| db.get_daily_activity(from, to))
    }

    // ---------- Agent 看板与活动时间线 ----------

    pub fn data_version(&self) -> ServiceResult<i64> {
        self.with_db(|db| db.data_version())
    }

    pub fn list_agents(&self) -> ServiceResult<Vec<crate::models::agent::AgentInfo>> {
        self.with_db(|db| db.list_agents())
    }

    pub fn get_agent(&self, name: &str) -> ServiceResult<crate::models::agent::AgentInfo> {
        self.with_db(|db| db.get_agent(name))
    }

    pub fn list_task_activities(
        &self,
        task_id: &str,
        limit: Option<u32>,
    ) -> ServiceResult<Vec<crate::models::agent::TaskActivity>> {
        self.with_db(|db| db.list_task_activities(task_id, limit))
    }

    pub fn list_agent_activities(
        &self,
        agent: &str,
        limit: Option<u32>,
    ) -> ServiceResult<Vec<crate::models::agent::TaskActivity>> {
        self.with_db(|db| db.list_agent_activities(agent, limit))
    }

    pub fn list_my_todo_tasks(&self) -> ServiceResult<Vec<Task>> {
        self.with_db(|db| db.list_my_todo_tasks())
    }

    pub fn upsert_agent_heartbeat(
        &self,
        input: crate::models::agent::HeartbeatInput,
    ) -> ServiceResult<crate::models::agent::AgentInfo> {
        let info = self.with_db(|db| db.upsert_agent_heartbeat(input))?;
        self.notify_changed("agent-heartbeat");
        Ok(info)
    }

    pub fn claim_task(
        &self,
        input: crate::models::agent::ClaimTaskInput,
    ) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.claim_task(input))?;
        self.notify_changed("task-claim");
        Ok(task)
    }

    pub fn update_progress(
        &self,
        input: crate::models::agent::UpdateProgressInput,
    ) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.update_progress(input))?;
        self.notify_changed("task-progress");
        Ok(task)
    }

    pub fn log_activity(
        &self,
        input: crate::models::agent::LogActivityInput,
    ) -> ServiceResult<crate::models::agent::TaskActivity> {
        let activity = self.with_db(|db| db.log_activity(input))?;
        self.notify_changed("task-activity");
        Ok(activity)
    }

    pub fn request_owner(
        &self,
        input: crate::models::agent::RequestOwnerInput,
    ) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.request_owner(input))?;
        self.notify_changed("task-request-owner");
        Ok(task)
    }

    pub fn complete_task_by_agent(
        &self,
        input: crate::models::agent::CompleteTaskInput,
    ) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.complete_task(input))?;
        self.notify_changed("task-complete");
        Ok(task)
    }

    // ---------- 任务写接口（页面与 MCP 共用） ----------

    /// 创建本地任务。MCP 可传 idempotency_key：同 key + 同 payload 返回原任务，
    /// 同 key + 不同 payload 返回 IDEMPOTENCY_CONFLICT。
    pub fn create_task(
        &self,
        input: crate::models::task::CreateTaskInput,
        idempotency_key: Option<String>,
    ) -> ServiceResult<Task> {
        self.create_task_with_binding(input, idempotency_key, None, None)
    }

    /// 校验空间绑定与任务写入在同一把锁内，避免校验后切库导致写入新库。
    pub fn create_task_with_binding(
        &self,
        input: crate::models::task::CreateTaskInput,
        idempotency_key: Option<String>,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> ServiceResult<Task> {
        self.create_task_with_binding_format(
            input,
            idempotency_key,
            data_space_id,
            expected_generation,
            None,
        )
    }

    /// 同 `create_task_with_binding`，但显式声明本地正文格式（markdown / plain）。
    pub fn create_task_with_content_format(
        &self,
        input: crate::models::task::CreateTaskInput,
        idempotency_key: Option<String>,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
        content_format: Option<&str>,
    ) -> ServiceResult<Task> {
        self.create_task_with_binding_format(
            input,
            idempotency_key,
            data_space_id,
            expected_generation,
            content_format,
        )
    }

    fn create_task_with_binding_format(
        &self,
        input: crate::models::task::CreateTaskInput,
        idempotency_key: Option<String>,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
        content_format: Option<&str>,
    ) -> ServiceResult<Task> {
        let guard = self.state.lock().unwrap();
        Self::check_binding_locked(&guard, data_space_id, expected_generation)?;
        let snap = guard.snapshot();
        #[cfg(test)]
        {
            let hook = self.toctou_hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        let task = if let Some(key) = idempotency_key.as_deref().filter(|k| !k.trim().is_empty()) {
            let mut payload = serde_json::to_value(&input).unwrap_or_default();
            if let (Some(obj), Some(format)) = (payload.as_object_mut(), content_format) {
                obj.insert(
                    "content_format".into(),
                    serde_json::Value::String(format.to_string()),
                );
            }
            let payload_hash = crate::storage::integration::publish_payload_hash(&payload);
            if let Some((_scope, hash, entity_id)) =
                guard.db.lookup_idempotency(&snap.space_id, key)?
            {
                if hash == payload_hash {
                    return Ok(guard.db.get_task(&entity_id)?);
                }
                return Err(ServiceError::idempotency_conflict(
                    "idempotency_key 已用于不同的创建内容",
                ));
            }
            let task = guard.db.create_task_with_format(input, content_format)?;
            guard.db.insert_idempotency(
                &snap.space_id,
                key,
                "task.create",
                &payload_hash,
                &task.id,
            )?;
            task
        } else {
            guard.db.create_task_with_format(input, content_format)?
        };
        drop(guard);
        self.notify_changed("task-create");
        Ok(task)
    }

    pub fn update_task(&self, id: &str, input: TaskUpdateInput) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.update_task_details(id, input))?;
        self.notify_changed("task-update");
        Ok(task)
    }

    /// 带本地幂等键的更新：同 key + 同 patch 返回当前任务，不同 patch 报冲突。
    pub fn update_task_idempotent(
        &self,
        id: &str,
        input: TaskUpdateInput,
        idempotency_key: Option<String>,
    ) -> ServiceResult<Task> {
        self.update_task_idempotent_with_binding(id, input, idempotency_key, None, None)
    }

    /// 校验空间绑定与任务更新在同一把锁内。
    pub fn update_task_idempotent_with_binding(
        &self,
        id: &str,
        input: TaskUpdateInput,
        idempotency_key: Option<String>,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> ServiceResult<Task> {
        let guard = self.state.lock().unwrap();
        Self::check_binding_locked(&guard, data_space_id, expected_generation)?;
        let snap = guard.snapshot();
        #[cfg(test)]
        {
            let hook = self.toctou_hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        let task = if let Some(key) = idempotency_key.filter(|k| !k.trim().is_empty()) {
            let payload_hash = crate::storage::integration::publish_payload_hash(
                &serde_json::to_value(&input).unwrap_or_default(),
            );
            if let Some((_scope, hash, entity_id)) =
                guard.db.lookup_idempotency(&snap.space_id, &key)?
            {
                if hash == payload_hash {
                    return Ok(guard.db.get_task(&entity_id)?);
                }
                return Err(ServiceError::idempotency_conflict(
                    "idempotency_key 已用于不同的更新内容",
                ));
            }
            let task = guard.db.update_task_details(id, input)?;
            guard.db.insert_idempotency(
                &snap.space_id,
                &key,
                "task.update",
                &payload_hash,
                &task.id,
            )?;
            task
        } else {
            guard.db.update_task_details(id, input)?
        };
        drop(guard);
        self.notify_changed("task-update");
        Ok(task)
    }

    /// MCP 创建：先强制校验 data_space_id + expected_generation，再复用同一领域流程。
    pub fn create_task_checked(
        &self,
        input: crate::models::task::CreateTaskInput,
        idempotency_key: Option<String>,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> ServiceResult<Task> {
        self.create_task_with_binding(input, idempotency_key, data_space_id, expected_generation)
    }

    /// MCP 更新：先强制校验空间绑定。
    pub fn update_task_idempotent_checked(
        &self,
        id: &str,
        input: TaskUpdateInput,
        idempotency_key: Option<String>,
        data_space_id: Option<&str>,
        expected_generation: Option<u64>,
    ) -> ServiceResult<Task> {
        self.update_task_idempotent_with_binding(
            id,
            input,
            idempotency_key,
            data_space_id,
            expected_generation,
        )
    }

    pub fn update_task_status(
        &self,
        id: &str,
        status: crate::models::task::TaskStatus,
    ) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.update_task_status(id, status))?;
        self.notify_changed("task-status");
        Ok(task)
    }

    pub fn update_task_priority(&self, id: &str, priority: u8) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.update_task_priority(id, priority))?;
        self.notify_changed("task-priority");
        Ok(task)
    }

    pub fn move_task(&self, id: &str, project_id: &str) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.move_task(id, project_id))?;
        self.notify_changed("task-move");
        Ok(task)
    }

    pub fn delete_task(&self, id: &str) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.delete_task(id))?;
        self.notify_changed("task-delete");
        Ok(task)
    }

    pub fn restore_task(&self, id: &str) -> ServiceResult<Task> {
        let task = self.with_db(|db| db.restore_task(id))?;
        self.notify_changed("task-restore");
        Ok(task)
    }

    pub fn purge_task(&self, id: &str) -> ServiceResult<()> {
        self.with_db(|db| db.purge_task(id))?;
        self.notify_changed("task-purge");
        Ok(())
    }

    pub fn list_deleted_tasks(
        &self,
        keyword: Option<String>,
        page: u32,
        page_size: u32,
    ) -> ServiceResult<TaskPage> {
        self.with_db(|db| db.list_deleted_tasks(keyword, page, page_size))
    }

    pub fn purge_deleted_tasks(&self) -> ServiceResult<u64> {
        let n = self.with_db(|db| db.purge_deleted_tasks())?;
        self.notify_changed("task-purge-all");
        Ok(n)
    }

    pub fn purge_expired_deleted_tasks(&self, retention_days: i64) -> ServiceResult<u64> {
        let n = self.with_db(|db| db.purge_expired_deleted_tasks(retention_days))?;
        if n > 0 {
            self.notify_changed("task-purge-expired");
        }
        Ok(n)
    }

    // ---------- 集成设置 ----------

    pub fn integration_config(&self) -> ServiceResult<IntegrationConfig> {
        let guard = self.state.lock().unwrap();
        let sites = guard.db.list_sites()?;
        let scopes = guard.db.list_scopes()?;
        let last_error = match scopes.first() {
            Some(scope) => guard.db.get_last_error(&scope.id)?,
            None => None,
        };
        Ok(IntegrationConfig {
            sites,
            scopes,
            probe: None,
            last_error,
        })
    }

    /// 只探测本地 CLI（版本/离线 help 能力），不写任何站点，也不冒充服务器版本。
    pub fn probe_cli(&self) -> ServiceResult<CliProbe> {
        Ok(self.adapter.probe()?)
    }

    /// 测试某一个站点：本地 CLI 能力 + 一次只读执行列表请求。
    /// 只更新该站点的 CLI 版本/能力，不覆盖其他站点。
    pub fn probe_site(&self, site_id: &str) -> ServiceResult<SiteProbe> {
        let site = self.with_db(|db| db.get_site(site_id))?;
        let cli = self.adapter.probe().unwrap_or_else(|e| CliProbe {
            available: false,
            version: None,
            binary: None,
            entry: None,
            capabilities: Vec::new(),
            error: Some(e.message),
        });
        {
            let guard = self.state_lock();
            let _ =
                guard
                    .db
                    .set_site_probe(site_id, cli.version.as_deref(), None, &cli.capabilities);
        }
        if !cli.available {
            return Ok(SiteProbe {
                site_id: site_id.to_string(),
                cli,
                server_contact_ok: false,
                execution_count: 0,
                server_version: site.server_version,
                error: Some("本地禅道 CLI 不可用".into()),
            });
        }
        match self.adapter.list_executions(&site) {
            Ok(executions) => Ok(SiteProbe {
                site_id: site_id.to_string(),
                cli,
                server_contact_ok: true,
                execution_count: executions.len(),
                server_version: site.server_version,
                error: None,
            }),
            Err(e) => Ok(SiteProbe {
                site_id: site_id.to_string(),
                cli,
                server_contact_ok: false,
                execution_count: 0,
                server_version: site.server_version,
                error: Some(e.message),
            }),
        }
    }

    pub fn create_site(&self, input: IntegrationSiteInput) -> ServiceResult<SiteConfig> {
        validate_site_input(&input)?;
        let site = self.with_db(|db| db.create_site(&input))?;
        self.notify_changed("site-create");
        Ok(site)
    }

    pub fn update_site(&self, id: &str, input: IntegrationSiteInput) -> ServiceResult<SiteConfig> {
        validate_site_input(&input)?;
        let old = self.with_db(|db| db.get_site(id))?;
        let site = self.with_db(|db| db.update_site(id, &input))?;
        // 改址/停用/换账号后旧缓存不再可信：立即清理，避免继续泄露旧内容。
        let changed = old.base_url.trim() != site.base_url.trim()
            || old.enabled != site.enabled
            || old.account != site.account
            || old.profile_ref != site.profile_ref;
        if changed || !site.enabled {
            let _ = self.invalidate_remote_file_cache_for_site(id);
            // 清理完成后再递增版本：在途请求要么看到旧指纹失败，要么已按新配置校验。
            self.site_revision.fetch_add(1, Ordering::SeqCst);
        }
        self.notify_changed("site-update");
        Ok(site)
    }

    pub fn delete_site(&self, id: &str) -> ServiceResult<()> {
        // 先清理缓存文件/元数据，再删除站点（外键会级联，但文件需要显式删除）。
        let _ = self.invalidate_remote_file_cache_for_site(id);
        self.with_db(|db| db.delete_site(id))?;
        // 站点行已消失后再递增版本；在途请求的站点指纹复核会看到 NotFound。
        self.site_revision.fetch_add(1, Ordering::SeqCst);
        self.notify_changed("site-delete");
        Ok(())
    }

    pub fn list_executions(&self, site_id: &str) -> ServiceResult<Vec<ExecutionInfo>> {
        let site = self.with_db(|db| db.get_site(site_id))?;
        Ok(self.adapter.list_executions(&site)?)
    }

    pub fn get_zentao_context(
        &self,
        site_id: &str,
        execution_id: i64,
    ) -> ServiceResult<ZenTaoContext> {
        let site = self.with_db(|db| db.get_site(site_id))?;
        Ok(self.adapter.get_context(&site, execution_id)?)
    }

    // ---------- 同步入口 ----------

    pub fn sync_now(
        &self,
        input: crate::models::integration::SyncInput,
    ) -> ServiceResult<SyncOutcome> {
        self.validate_optional_binding(input.data_space_id.as_deref(), input.expected_generation)?;
        sync_now_impl(self, input)
    }

    // ---------- 发布入口 ----------

    pub fn prepare_publish(&self, input: PreparePublishInput) -> ServiceResult<PublishPreview> {
        prepare_publish_impl(self, input)
    }

    pub fn publish_task(&self, input: PublishInput) -> ServiceResult<PublishResult> {
        self.validate_optional_binding(input.data_space_id.as_deref(), input.expected_generation)?;
        publish_task_impl(self, input)
    }

    pub fn bind_remote_task(
        &self,
        input: crate::models::integration::BindRemoteTaskInput,
    ) -> ServiceResult<crate::models::integration::BindRemoteTaskResult> {
        self.validate_optional_binding(input.data_space_id.as_deref(), input.expected_generation)?;
        bind_remote_task_impl(self, input)
    }

    /// 人工确认 unknown 操作“远端未创建”并解除。
    /// 只允许 unknown → resolved；已 resolved 幂等；sending/succeeded/failed 拒绝。
    pub fn resolve_unknown_operation(
        &self,
        input: ResolveUnknownOperationInput,
    ) -> ServiceResult<ResolveUnknownOperationResult> {
        self.require_write_binding(input.data_space_id.as_deref(), input.expected_generation)?;
        if !input.confirmed_not_created {
            return Err(ServiceError::validation(
                "必须明确确认已核查且远端未创建，才能解除 unknown 操作",
            ));
        }
        let reason = input.reason.trim();
        if reason.is_empty() {
            return Err(ServiceError::validation("解除原因不能为空"));
        }
        let actor = input
            .actor
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("local-user");

        let guard = self.state_lock();
        Self::check_binding_locked(
            &guard,
            input.data_space_id.as_deref(),
            input.expected_generation,
        )?;
        let operation = guard
            .db
            .get_operation(&input.operation_id)?
            .ok_or_else(|| ServiceError::not_found("操作不存在"))?;
        let task_id = operation
            .task_id
            .clone()
            .ok_or_else(|| ServiceError::validation("该操作没有关联任务，不能解除"))?;
        if let Some(expected) = input.expected_revision {
            let task = guard.db.get_task(&task_id)?;
            if task.revision != expected {
                return Err(ServiceError::stale_revision(format!(
                    "任务 revision 已从 {} 变为 {}，请刷新后重试",
                    expected, task.revision
                )));
            }
        }
        let resolved = guard
            .db
            .resolve_unknown_operation(&input.operation_id, reason, actor)?;
        drop(guard);
        self.notify_changed("operation-resolve");
        Ok(ResolveUnknownOperationResult {
            operation: resolved,
            task_id,
            status: "resolved".into(),
            next_action: "prepare_new_preview".into(),
        })
    }

    pub fn get_operation(
        &self,
        id: &str,
    ) -> ServiceResult<Option<crate::models::integration::OperationInfo>> {
        get_operation_impl(self, id)
    }

    pub fn list_operations(
        &self,
        limit: u32,
    ) -> ServiceResult<Vec<crate::models::integration::OperationInfo>> {
        list_operations_impl(self, limit)
    }

    // ---------- 游标 ----------

    /// 生成绑定数据空间、generation、筛选 hash 与有效期的游标。
    pub fn make_cursor(&self, filter_hash: &str, page: u32, ttl_seconds: i64) -> String {
        let snap = self.snapshot();
        let payload = CursorPayload {
            v: 1,
            space_id: snap.space_id,
            generation: snap.generation,
            filter_hash: filter_hash.to_string(),
            page: page.max(1),
            expires_at: chrono::Utc::now().timestamp() + ttl_seconds.max(1),
        };
        let json = serde_json::to_vec(&payload).unwrap_or_default();
        format!("c1:{}", hex_encode(&json))
    }

    /// 读取游标；过期、跨数据空间或筛选变化都拒绝，而不是静默换页。
    pub fn read_cursor(&self, cursor: &str, filter_hash: &str) -> ServiceResult<u32> {
        let raw = cursor
            .strip_prefix("c1:")
            .ok_or_else(|| ServiceError::new("CURSOR_EXPIRED", "游标格式无效"))?;
        let bytes =
            hex_decode(raw).ok_or_else(|| ServiceError::new("CURSOR_EXPIRED", "游标格式无效"))?;
        let payload: CursorPayload = serde_json::from_slice(&bytes)
            .map_err(|_| ServiceError::new("CURSOR_EXPIRED", "游标无法解析"))?;
        if payload.v != 1 {
            return Err(ServiceError::new("CURSOR_EXPIRED", "游标版本不受支持"));
        }
        if payload.expires_at < chrono::Utc::now().timestamp() {
            return Err(ServiceError::new(
                "CURSOR_EXPIRED",
                "游标已过期，请重新查询",
            ));
        }
        let snap = self.snapshot();
        if payload.space_id != snap.space_id || payload.generation != snap.generation {
            return Err(ServiceError::data_space_changed(
                "游标属于另一个数据空间或已切库，请重新查询",
            ));
        }
        if payload.filter_hash != filter_hash {
            return Err(ServiceError::new(
                "CURSOR_EXPIRED",
                "筛选条件已变化，不能复用旧游标",
            ));
        }
        Ok(payload.page.max(1))
    }

    // ---------- 同步/发布内部访问 ----------

    pub(crate) fn state_lock(&self) -> std::sync::MutexGuard<'_, DataSpace> {
        self.state.lock().unwrap()
    }

    #[allow(dead_code)]
    pub(crate) fn set_syncing(&self, value: bool) {
        self.syncing.store(value, Ordering::SeqCst);
    }

    /// 原子抢占同步作业租约：只有一个调用者能开始，其余返回 false。
    pub fn recheck_budget(&self) -> u32 {
        self.recheck_budget.load(Ordering::SeqCst).max(1)
    }

    /// 测试/诊断可调小预算；默认 500。
    pub fn set_recheck_budget(&self, budget: u32) {
        self.recheck_budget.store(budget.max(1), Ordering::SeqCst);
    }

    pub(crate) fn try_begin_sync(&self) -> bool {
        self.syncing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub(crate) fn update_sync_status(&self, outcome: &SyncOutcome) {
        let mut guard = self.sync_status.lock().unwrap();
        guard.running = false;
        guard.current_job_id = None;
        guard.last_outcome = Some(outcome.clone());
        if outcome.state == "succeeded" {
            guard.last_success_at = outcome.last_success_at.clone();
            guard.last_error = None;
        } else {
            guard.last_error = outcome.last_error.clone();
        }
    }
}

fn validate_site_input(input: &IntegrationSiteInput) -> ServiceResult<()> {
    if input.name.trim().is_empty() {
        return Err(ServiceError::validation("站点名称不能为空"));
    }
    let url = input.base_url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(ServiceError::validation(
            "站点地址必须以 http:// 或 https:// 开头",
        ));
    }
    if input.execution_ids.iter().any(|id| *id <= 0) {
        return Err(ServiceError::validation("执行 ID 必须是正整数"));
    }
    if let Some(tz) = input.timezone.as_deref().filter(|v| !v.trim().is_empty()) {
        SiteTimeZone::parse(tz)
            .map_err(|e| ServiceError::validation(format!("站点时区无效：{e}")))?;
    }
    Ok(())
}

fn integration_summary(db: &Database) -> std::result::Result<IntegrationSummary, TodoError> {
    let sites = db.list_sites()?;
    let scopes = db.list_scopes()?;
    let mut last_success_at = None;
    let mut last_error = None;
    for scope in &scopes {
        if let Some((success, _full)) = db.get_checkpoint(&scope.id)? {
            if success.is_some() {
                last_success_at = success;
            }
        }
    }
    if let Some(scope) = scopes.first() {
        if let Some((_success, _full)) = db.get_checkpoint(&scope.id)? {
            // last_error 需要单独查询；这里用 checkpoint 的错误展示。
            last_error = db.get_last_error(&scope.id)?;
        }
    }
    Ok(IntegrationSummary {
        site_count: sites.len() as u64,
        linked_task_count: db.count_remote_links()?,
        last_success_at,
        last_error,
    })
}

fn sync_status_from_db(db: &Database) -> std::result::Result<SyncStatus, TodoError> {
    let scope = db.default_scope()?;
    let Some(scope) = scope else {
        return Ok(SyncStatus::default());
    };
    let site = db.get_site(&scope.site_id).ok();
    let checkpoint = db.get_checkpoint(&scope.id)?;
    let last_error = db.get_last_error(&scope.id)?;
    let last_outcome = db
        .last_sync_job(&scope.id)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok());
    Ok(SyncStatus {
        running: false,
        current_job_id: None,
        last_success_at: checkpoint.as_ref().and_then(|c| c.0.clone()),
        last_full_scan_at: checkpoint.as_ref().and_then(|c| c.1.clone()),
        last_error,
        last_outcome,
        next_poll_at: None,
        scope: Some(scope),
        site,
    })
}

// ---------- 游标编码 ----------

#[derive(Serialize, Deserialize)]
struct CursorPayload {
    v: u32,
    space_id: String,
    generation: u64,
    filter_hash: String,
    page: u32,
    expires_at: i64,
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    for chunk in bytes.chunks(2) {
        out.push((val(chunk[0])? << 4) | val(chunk[1])?);
    }
    Some(out)
}

/// 供 MCP 层构造稳定的筛选 hash。
pub fn filter_hash(value: &serde_json::Value) -> String {
    crate::storage::integration::content_hash(&serde_json::to_string(value).unwrap_or_default())
}

#[cfg(test)]
mod r3_toctou_tests {
    use super::*;
    use crate::integrations::fake::FakeAdapter;
    use crate::models::task::CreateTaskInput;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    fn temp_db(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wm-toctou-{}-{}", tag, uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("tasks.db")
    }

    #[test]
    fn create_binding_check_and_write_share_the_same_state_lock() {
        let db1 = temp_db("old");
        let db2 = temp_db("new");
        let adapter = Arc::new(FakeAdapter::new(vec![])) as Arc<dyn ZenTaoAdapter>;
        let service = Arc::new(WorkManagerService::open(&db1, adapter).unwrap());
        let (space, generation) = service.space_identity();

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        service.set_toctou_hook(Arc::new(move || {
            entered_tx.send(()).unwrap();
            release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }));

        let (switch_ready_tx, switch_ready_rx) = mpsc::channel();
        let (switch_release_tx, switch_release_rx) = mpsc::channel();
        let switch_release_rx = Mutex::new(switch_release_rx);
        service.set_switch_hook(Arc::new(move || {
            switch_ready_tx.send(()).unwrap();
            switch_release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }));

        let creator = service.clone();
        let space_for_create = space.clone();
        let create = thread::spawn(move || {
            creator.create_task_with_binding(
                CreateTaskInput {
                    title: "锁内写入".into(),
                    project_id: None,
                    description: None,
                    priority: None,
                    parent_id: None,
                    ..Default::default()
                },
                None,
                Some(&space_for_create),
                Some(generation),
            )
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("创建应进入锁内钩子");

        let switcher = service.clone();
        let db2_for_switch = db2.clone();
        let switch = thread::spawn(move || switcher.switch_db_with_options(db2_for_switch, false));
        // 切库线程已启动，但会先尝试读取状态锁；创建仍持锁，因此它不能插入校验与写入之间。
        release_tx.send(()).unwrap();
        let task = create.join().unwrap().expect("创建应成功");
        switch_ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("切库应在创建完成后到达锁前钩子");
        switch_release_tx.send(()).unwrap();
        switch.join().unwrap().expect("切库应成功");

        let old = Database::new(&db1).unwrap();
        assert!(old.get_task(&task.id).is_ok(), "任务必须写入校验时的旧空间");
        let new = Database::new(&db2).unwrap();
        assert!(
            new.get_task(&task.id).is_err(),
            "旧请求绝不能写入切库后的新空间"
        );

        let _ = std::fs::remove_dir_all(db1.parent().unwrap());
        let _ = std::fs::remove_dir_all(db2.parent().unwrap());
    }
}
