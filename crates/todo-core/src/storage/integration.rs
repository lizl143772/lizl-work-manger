//! 禅道集成的存储层：数据空间身份、站点/范围、远端映射与快照、同步作业、
//! 发布预览/outbox、操作审计与本地幂等键。
//!
//! 所有方法都在短事务内完成；网络调用绝不在这里发生（由服务层在事务外调用
//! 适配器）。远端实体身份使用 `(site_id, object_type, remote_id)` 唯一约束。

use chrono::Utc;
use rusqlite::{params, params_from_iter, OptionalExtension};
use uuid::Uuid;

use crate::error::{Result, TodoError};
use crate::integrations::time::{minutes_between, parse_remote_datetime, SiteTimeZone};
use crate::models::integration::{
    IntegrationSiteInput, OperationInfo, PublishPreview, RemoteFileCacheRecord, RemoteLinkInfo,
    RemoteTaskData, RemoteTaskState, SiteConfig, SyncScope,
};
use crate::models::task::{Task, TaskStatus};
use crate::storage::db::Database;

/// 切库/启动前的只读身份探测结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SpaceIdentity {
    /// 文件不存在（合法新库路径）。
    Missing,
    /// 文件存在但没有 data_space_meta（旧 schema），可迁移。
    Legacy,
    /// 已确认的空间身份。
    Known(String),
    /// 只读模式无法确认（例如未合并 WAL）；需要用户显式允许才可打开。
    Unverifiable(String),
}

fn sidecar_path(path: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}{}", path.to_string_lossy(), suffix))
}

/// 带未合并 WAL 的库无法用 immutable 读取最新身份；复制到临时目录后读取，
/// 原始文件与侧车完全不变。仅在只读探测无法确认时使用。
fn inspect_identity_via_temp_copy(path: &std::path::Path) -> Option<SpaceIdentity> {
    let dir = std::env::temp_dir().join(format!("wm-inspect-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).ok()?;
    let main_copy = dir.join("inspect.db");
    let mut copied = false;
    for suffix in ["", "-wal", "-shm"] {
        let from = sidecar_path(path, suffix);
        if from.exists() {
            let to = if suffix.is_empty() {
                main_copy.clone()
            } else {
                sidecar_path(&main_copy, suffix)
            };
            if std::fs::copy(&from, &to).is_err() {
                let _ = std::fs::remove_dir_all(&dir);
                return None;
            }
            copied = true;
        }
    }
    if !copied {
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let conn = rusqlite::Connection::open(&main_copy).ok();
    let result = conn.and_then(|conn| {
        let has_table: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'data_space_meta'",
                [],
                |row| row.get(0),
            )
            .ok()?;
        if has_table == 0 {
            return Some(SpaceIdentity::Legacy);
        }
        let id: Option<String> = conn
            .query_row(
                "SELECT value FROM data_space_meta WHERE key = 'space_id'",
                [],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten();
        Some(match id {
            Some(id) if !id.trim().is_empty() => SpaceIdentity::Known(id),
            _ => SpaceIdentity::Legacy,
        })
    });
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// 远端链接的内部行。
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct RemoteLinkRow {
    pub id: String,
    pub local_task_id: Option<String>,
    pub site_id: String,
    pub object_type: String,
    pub remote_id: String,
    pub raw_status: Option<String>,
    pub remote_state: Option<String>,
    pub availability: String,
    pub web_url: Option<String>,
    pub last_synced_at: Option<String>,
    /// 关联建立方式（imported/published/bound）；v13 前的历史链接为 None。
    pub origin: Option<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct OutboxRow {
    pub operation_id: String,
    pub space_id: String,
    pub task_id: String,
    pub site_id: String,
    pub idempotency_key: String,
    pub payload_hash: String,
    pub payload_json: String,
    pub expected_revision: Option<i64>,
    pub state: String,
    pub attempts: i64,
    pub remote_id: Option<String>,
    pub remote_web_url: Option<String>,
    pub last_error: Option<String>,
    pub resolved_at: Option<String>,
    pub resolved_by: Option<String>,
    pub resolution_reason: Option<String>,
    pub supersedes_operation_id: Option<String>,
}

/// 一次远端任务落库的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportOutcome {
    Created(String),
    Updated(String),
    /// 远端取消/未知终结：只更新链接与快照，不投影为本地完成。
    SnapshotOnly,
    /// 本地已软删除/永久清理：保持隐藏，不复活。
    Hidden,
    /// 远端快照与本地任务都未变化；不递增 revision、不触发页面刷新。
    Unchanged,
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

/// 稳定且不依赖哈希库的内容指纹（FNV-1a 64）。
pub(crate) fn content_hash(text: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in text.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", hash)
}

/// 由站点地址与远端编号拼出禅道经典页面地址。适配器若返回了 `web_url`，
/// 优先使用远端给的值。
pub(crate) fn build_web_url(base_url: &str, remote_id: &str) -> String {
    let base = base_url.trim_end_matches('/');
    format!("{}/index.php?m=task&f=view&taskID={}", base, remote_id)
}

/// 远端优先级 1..4（1 最紧急）→ 本地 0..3。有损投影，原值另存快照。
fn project_priority(remote: Option<i32>) -> u8 {
    match remote {
        Some(1) => 3,
        Some(2) => 2,
        Some(3) | Some(4) => 1,
        _ => 0,
    }
}

/// 追加一条去重、限长的同步警告。
pub(crate) fn push_warning(warnings: &mut Vec<String>, message: impl Into<String>) {
    let message = message.into();
    if warnings.len() < 20 && !warnings.iter().any(|w| w == &message) {
        warnings.push(message);
    }
}

fn site_timezone(site: &SiteConfig, warnings: &mut Vec<String>) -> SiteTimeZone {
    match SiteTimeZone::parse(&site.timezone) {
        Ok(tz) => tz,
        Err(e) => {
            push_warning(warnings, e);
            SiteTimeZone::default_shanghai()
        }
    }
}

/// 把远端真实开始/完成时间按站点时区归一化为 UTC，并计算本地耗时分钟数。
/// 原始值仍保留在 remote 快照中；绝不用“本次同步时刻”补齐。
fn normalized_remote_times(
    remote: &RemoteTaskData,
    tz: &SiteTimeZone,
    warnings: &mut Vec<String>,
) -> (Option<String>, Option<String>, Option<i32>) {
    let start = parse_remote_datetime(remote.real_started.as_deref(), tz);
    let end = parse_remote_datetime(remote.finished_date.as_deref(), tz);
    if let Some(w) = start.warning.clone() {
        push_warning(warnings, format!("任务 {} 开始时间：{}", remote.id, w));
    }
    if let Some(w) = end.warning.clone() {
        push_warning(warnings, format!("任务 {} 完成时间：{}", remote.id, w));
    }
    let spent = minutes_between(start.utc, end.utc);
    (start.normalized(), end.normalized(), spent)
}

impl Database {
    // ---------- 数据空间身份 ----------

    pub fn init_data_space_meta(&self) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "INSERT OR IGNORE INTO data_space_meta (key, value) VALUES ('space_id', ?1)",
            params![Uuid::new_v4().to_string()],
        )?;
        self.conn.execute(
            "INSERT OR IGNORE INTO data_space_meta (key, value) VALUES ('generation', '1')",
            [],
        )?;
        self.conn.execute(
            "INSERT OR IGNORE INTO data_space_meta (key, value) VALUES ('created_at', ?1)",
            params![now],
        )?;
        Ok(())
    }

    /// 只读窥探数据库身份，不触发迁移、不创建 WAL/侧车。
    /// 使用 `immutable=1` 打开，确保被拒绝的克隆/备份字节不变。
    pub(crate) fn inspect_space_identity(path: &std::path::Path) -> Result<SpaceIdentity> {
        if !path.exists() {
            return Ok(SpaceIdentity::Missing);
        }
        let wal = sidecar_path(path, "-wal");
        let wal_present = wal.metadata().map(|m| m.len() > 0).unwrap_or(false);
        let text = path.to_string_lossy().to_string();
        let text = if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
            format!("//{}", rest)
        } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
            rest.to_string()
        } else {
            text
        };
        let normalized = text.replace('\\', "/");
        let uri = if normalized.starts_with('/') {
            format!("file:{}?mode=ro&immutable=1", normalized)
        } else {
            format!("file:///{}?mode=ro&immutable=1", normalized)
        };
        let conn = match rusqlite::Connection::open_with_flags(
            &uri,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        ) {
            Ok(conn) => conn,
            Err(e) => return Ok(SpaceIdentity::Unverifiable(format!("只读打开失败：{e}"))),
        };
        let has_table: i64 = match conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'data_space_meta'",
            [],
            |row| row.get(0),
        ) {
            Ok(v) => v,
            Err(e) => {
                return Ok(SpaceIdentity::Unverifiable(format!(
                    "读取 schema 失败：{e}"
                )))
            }
        };
        if has_table == 0 {
            return Ok(if wal_present {
                SpaceIdentity::Unverifiable(
                    "旧库带未合并的 WAL，无法在只读模式下确认空间身份".into(),
                )
            } else {
                SpaceIdentity::Legacy
            });
        }
        let space_id: Option<String> = conn
            .query_row(
                "SELECT value FROM data_space_meta WHERE key = 'space_id'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap_or(None);
        match space_id {
            Some(id) if !id.trim().is_empty() => Ok(SpaceIdentity::Known(id)),
            _ if wal_present => Ok(inspect_identity_via_temp_copy(path).unwrap_or_else(|| {
                SpaceIdentity::Unverifiable(
                    "数据库带未合并的 WAL，且临时副本也无法确认空间身份".into(),
                )
            })),
            _ => Ok(SpaceIdentity::Legacy),
        }
    }

    /// 兼容旧调用：只返回可见的 space_id。
    pub fn peek_space_id(path: &std::path::Path) -> Result<Option<String>> {
        match Self::inspect_space_identity(path)? {
            SpaceIdentity::Known(id) => Ok(Some(id)),
            _ => Ok(None),
        }
    }

    pub fn data_space_id(&self) -> Result<String> {
        self.conn
            .query_row(
                "SELECT value FROM data_space_meta WHERE key = 'space_id'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| TodoError::DatabaseError(rusqlite::Error::QueryReturnedNoRows))
    }

    pub fn data_space_generation(&self) -> Result<u64> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM data_space_meta WHERE key = 'generation'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.and_then(|v| v.parse::<u64>().ok()).unwrap_or(1))
    }

    /// 切库时把新一代写入新库，返回新 generation。
    pub fn bump_data_space_generation(&self, generation: u64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO data_space_meta (key, value) VALUES ('generation', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![generation.to_string()],
        )?;
        Ok(())
    }

    /// 显式把当前库重置为新的数据空间身份（只由用户确认的“克隆库生成新身份”调用）。
    ///
    /// 同一事务内迁移所有带空间身份的本地记录，保留 unknown 活跃阻塞、幂等键与
    /// 操作链；存在进行中的发布/同步作业时拒绝，避免在途结果提交到错误空间。
    pub(crate) fn reset_data_space_identity(&self, new_space_id: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        let in_flight: i64 = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM publish_outbox WHERE state IN ('pending','sending'))
                  + (SELECT COUNT(*) FROM sync_jobs WHERE state = 'running')",
            [],
            |row| row.get(0),
        )?;
        if in_flight > 0 {
            return Err(TodoError::Conflict(
                "存在进行中的发布或同步作业，拒绝重置数据空间身份；请等待作业停稳后重试".into(),
            ));
        }
        tx.execute(
            "INSERT INTO data_space_meta (key, value) VALUES ('space_id', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![new_space_id],
        )?;
        tx.execute(
            "UPDATE publish_outbox SET space_id = ?1 WHERE space_id <> ?1",
            params![new_space_id],
        )?;
        tx.execute(
            "UPDATE idempotency_keys SET space_id = ?1 WHERE space_id <> ?1",
            params![new_space_id],
        )?;
        tx.execute(
            "UPDATE sync_jobs SET data_space_id = ?1",
            params![new_space_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ---------- 站点与范围 ----------

    fn map_site(row: &rusqlite::Row) -> rusqlite::Result<SiteConfig> {
        let caps: String = row.get(10)?;
        Ok(SiteConfig {
            id: row.get(0)?,
            provider: row.get(1)?,
            name: row.get(2)?,
            base_url: row.get(3)?,
            profile_ref: row.get(4)?,
            account: row.get(5)?,
            display_name: row.get(6)?,
            timezone: row.get(7)?,
            server_version: row.get(8)?,
            cli_version: row.get(9)?,
            capabilities: serde_json::from_str(&caps).unwrap_or_default(),
            enabled: row.get::<_, i32>(11)? == 1,
            created_at: row.get(12)?,
            updated_at: row.get(13)?,
        })
    }

    const SITE_COLUMNS: &'static str = "id, provider, name, base_url, profile_ref, account, display_name, timezone, server_version, cli_version, capabilities_json, enabled, created_at, updated_at";

    pub fn list_sites(&self) -> Result<Vec<SiteConfig>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM integration_sites ORDER BY created_at ASC",
            Self::SITE_COLUMNS
        ))?;
        let rows = stmt.query_map([], Self::map_site)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_site(&self, id: &str) -> Result<SiteConfig> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {} FROM integration_sites WHERE id = ?1",
                    Self::SITE_COLUMNS
                ),
                params![id],
                Self::map_site,
            )
            .optional()?
            .ok_or_else(|| TodoError::NotFound(format!("站点 {} 不存在", id)))
    }

    pub fn create_site(&self, input: &IntegrationSiteInput) -> Result<SiteConfig> {
        let now = now_rfc3339();
        let id = Uuid::new_v4().to_string();
        let caps = serde_json::to_string(&Vec::<String>::new()).unwrap_or_else(|_| "[]".into());
        let timezone = input
            .timezone
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("Asia/Shanghai");
        self.conn.execute(
            "INSERT INTO integration_sites
             (id, provider, name, base_url, profile_ref, account, display_name, timezone, server_version, cli_version, capabilities_json, enabled, created_at, updated_at)
             VALUES (?1, 'zentao', ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, ?9, ?10, ?10)",
            params![
                id,
                input.name.trim(),
                input.base_url.trim(),
                input.profile_ref.as_deref(),
                input.account.as_deref(),
                input.display_name.as_deref(),
                timezone,
                caps,
                if input.enabled.unwrap_or(true) { 1 } else { 0 },
                now
            ],
        )?;

        // 首轮一个站点对应一个默认范围；没有执行 ID 时也保留范围，等待用户补全。
        let scope_id = Uuid::new_v4().to_string();
        let exec_json = serde_json::to_string(&input.execution_ids).unwrap_or_else(|_| "[]".into());
        self.conn.execute(
            "INSERT INTO integration_scopes
             (id, site_id, account, execution_ids_json, assignment_filter, status_filter, history_days, interval_minutes, enabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'assignedTo', 'all', ?5, ?6, 1, ?7, ?7)",
            params![
                scope_id,
                id,
                input.account.as_deref().unwrap_or_default(),
                exec_json,
                input.history_days.unwrap_or(90),
                input.interval_minutes.unwrap_or(5).clamp(1, 1440),
                now
            ],
        )?;

        self.get_site(&id)
    }

    pub fn update_site(&self, id: &str, input: &IntegrationSiteInput) -> Result<SiteConfig> {
        let existing = self.get_site(id)?;
        let now = now_rfc3339();
        let timezone = input
            .timezone
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(existing.timezone.as_str());
        self.conn.execute(
            "UPDATE integration_sites SET name = ?1, base_url = ?2, profile_ref = ?3, account = ?4, display_name = ?5, timezone = ?6, enabled = ?7, updated_at = ?8 WHERE id = ?9",
            params![
                input.name.trim(),
                input.base_url.trim(),
                input.profile_ref.as_deref(),
                input.account.as_deref(),
                input.display_name.as_deref(),
                timezone,
                if input.enabled.unwrap_or(true) { 1 } else { 0 },
                now,
                id
            ],
        )?;

        // 同步更新该站点下的默认范围（首轮每个站点一个）。
        if let Some(scope) = self.default_scope_for_site(id)? {
            let exec_json =
                serde_json::to_string(&input.execution_ids).unwrap_or_else(|_| "[]".into());
            self.conn.execute(
                "UPDATE integration_scopes SET account = ?1, execution_ids_json = ?2, history_days = ?3, interval_minutes = ?4, enabled = ?5, updated_at = ?6 WHERE id = ?7",
                params![
                    input.account.as_deref().unwrap_or_default(),
                    exec_json,
                    input.history_days.unwrap_or(scope.history_days),
                    input.interval_minutes.unwrap_or(scope.interval_minutes).clamp(1, 1440),
                    if input.enabled.unwrap_or(true) { 1 } else { 0 },
                    now,
                    scope.id
                ],
            )?;
        }

        self.get_site(id)
    }

    pub fn set_site_probe(
        &self,
        id: &str,
        cli_version: Option<&str>,
        server_version: Option<&str>,
        capabilities: &[String],
    ) -> Result<()> {
        let caps = serde_json::to_string(capabilities).unwrap_or_else(|_| "[]".into());
        self.conn.execute(
            "UPDATE integration_sites SET cli_version = ?1, server_version = COALESCE(?2, server_version), capabilities_json = ?3, updated_at = ?4 WHERE id = ?5",
            params![cli_version, server_version, caps, now_rfc3339(), id],
        )?;
        Ok(())
    }

    /// 解除站点：删除站点配置、范围、链接与快照；本地任务保留（不删远端）。
    pub fn delete_site(&self, id: &str) -> Result<()> {
        let _ = self.get_site(id)?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM remote_links WHERE site_id = ?1", params![id])?;
        tx.execute(
            "DELETE FROM integration_scopes WHERE site_id = ?1",
            params![id],
        )?;
        // 远端附件缓存元数据随站点级联删除；缓存文件由服务层在删除前清理。
        tx.execute(
            "DELETE FROM remote_file_cache WHERE site_id = ?1",
            params![id],
        )?;
        tx.execute("DELETE FROM integration_sites WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    // ---------- 远端附件缓存元数据 ----------

    const REMOTE_FILE_CACHE_COLUMNS: &'static str = "site_id, file_id, local_task_id, object_type, object_id, mime, size_bytes, sha256, cache_key, source, read_state, site_origin, fetched_at, expires_at, last_verified_at, principal_key, principal_account";

    fn map_remote_file_cache(row: &rusqlite::Row) -> rusqlite::Result<RemoteFileCacheRecord> {
        Ok(RemoteFileCacheRecord {
            site_id: row.get(0)?,
            file_id: row.get(1)?,
            local_task_id: row.get(2)?,
            object_type: row.get(3)?,
            object_id: row.get(4)?,
            mime: row.get(5)?,
            size_bytes: row.get::<_, i64>(6)?.max(0) as u64,
            sha256: row.get(7)?,
            cache_key: row.get(8)?,
            source: row.get(9)?,
            read_state: row.get(10)?,
            site_origin: row.get(11)?,
            fetched_at: row.get(12)?,
            expires_at: row.get(13)?,
            last_verified_at: row.get(14)?,
            principal_key: row.get(15)?,
            principal_account: row.get(16)?,
        })
    }

    pub fn upsert_remote_file_cache(&self, record: &RemoteFileCacheRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO remote_file_cache
             (site_id, file_id, local_task_id, object_type, object_id, mime, size_bytes, sha256,
              cache_key, source, read_state, site_origin, fetched_at, expires_at, last_verified_at,
              principal_key, principal_account)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)
             ON CONFLICT(site_id, file_id) DO UPDATE SET
               local_task_id = excluded.local_task_id,
               object_type = excluded.object_type,
               object_id = excluded.object_id,
               mime = excluded.mime,
               size_bytes = excluded.size_bytes,
               sha256 = excluded.sha256,
               cache_key = excluded.cache_key,
               source = excluded.source,
               read_state = excluded.read_state,
               site_origin = excluded.site_origin,
               fetched_at = excluded.fetched_at,
               expires_at = excluded.expires_at,
               last_verified_at = excluded.last_verified_at,
               principal_key = excluded.principal_key,
               principal_account = excluded.principal_account",
            params![
                record.site_id,
                record.file_id,
                record.local_task_id,
                record.object_type,
                record.object_id,
                record.mime,
                record.size_bytes as i64,
                record.sha256,
                record.cache_key,
                record.source,
                record.read_state,
                record.site_origin,
                record.fetched_at,
                record.expires_at,
                record.last_verified_at,
                record.principal_key,
                record.principal_account,
            ],
        )?;
        Ok(())
    }

    pub fn get_remote_file_cache(
        &self,
        site_id: &str,
        file_id: &str,
    ) -> Result<Option<RemoteFileCacheRecord>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {} FROM remote_file_cache WHERE site_id = ?1 AND file_id = ?2",
                    Self::REMOTE_FILE_CACHE_COLUMNS
                ),
                params![site_id, file_id],
                Self::map_remote_file_cache,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_remote_file_cache_for_site(
        &self,
        site_id: &str,
    ) -> Result<Vec<RemoteFileCacheRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM remote_file_cache WHERE site_id = ?1 ORDER BY fetched_at ASC",
            Self::REMOTE_FILE_CACHE_COLUMNS
        ))?;
        let rows = stmt.query_map(params![site_id], Self::map_remote_file_cache)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_remote_file_cache(&self) -> Result<Vec<RemoteFileCacheRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM remote_file_cache ORDER BY fetched_at ASC",
            Self::REMOTE_FILE_CACHE_COLUMNS
        ))?;
        let rows = stmt.query_map([], Self::map_remote_file_cache)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn delete_remote_file_cache(&self, site_id: &str, file_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM remote_file_cache WHERE site_id = ?1 AND file_id = ?2",
            params![site_id, file_id],
        )?;
        Ok(())
    }

    pub fn delete_remote_file_cache_for_site(&self, site_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM remote_file_cache WHERE site_id = ?1",
            params![site_id],
        )?;
        Ok(())
    }

    fn map_scope(row: &rusqlite::Row) -> rusqlite::Result<SyncScope> {
        let exec: String = row.get(3)?;
        Ok(SyncScope {
            id: row.get(0)?,
            site_id: row.get(1)?,
            account: row.get(2)?,
            execution_ids: serde_json::from_str(&exec).unwrap_or_default(),
            assignment_filter: row.get(4)?,
            status_filter: row.get(5)?,
            history_days: row.get(6)?,
            interval_minutes: row.get(7)?,
            enabled: row.get::<_, i32>(8)? == 1,
            created_at: row.get(9)?,
            updated_at: row.get(10)?,
        })
    }

    const SCOPE_COLUMNS: &'static str = "id, site_id, account, execution_ids_json, assignment_filter, status_filter, history_days, interval_minutes, enabled, created_at, updated_at";

    pub fn list_scopes(&self) -> Result<Vec<SyncScope>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {} FROM integration_scopes ORDER BY created_at ASC",
            Self::SCOPE_COLUMNS
        ))?;
        let rows = stmt.query_map([], Self::map_scope)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_scope(&self, id: &str) -> Result<SyncScope> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {} FROM integration_scopes WHERE id = ?1",
                    Self::SCOPE_COLUMNS
                ),
                params![id],
                Self::map_scope,
            )
            .optional()?
            .ok_or_else(|| TodoError::NotFound(format!("同步范围 {} 不存在", id)))
    }

    pub fn default_scope_for_site(&self, site_id: &str) -> Result<Option<SyncScope>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM integration_scopes WHERE site_id = ?1 AND enabled = 1 ORDER BY created_at ASC LIMIT 1",
                    Self::SCOPE_COLUMNS
                ),
                params![site_id],
                Self::map_scope,
            )
            .optional()?)
    }

    /// 首轮只取第一个启用范围（单站点、单身份）。
    pub fn default_scope(&self) -> Result<Option<SyncScope>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM integration_scopes WHERE enabled = 1 ORDER BY created_at ASC LIMIT 1",
                    Self::SCOPE_COLUMNS
                ),
                [],
                Self::map_scope,
            )
            .optional()?)
    }

    // ---------- 远端链接、快照、任务导入 ----------

    pub(crate) fn find_link(
        &self,
        site_id: &str,
        object_type: &str,
        remote_id: &str,
    ) -> Result<Option<RemoteLinkRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT rl.id, rl.local_task_id, rl.site_id, rl.object_type, rl.remote_id,
                        rl.raw_status, rl.remote_state, rl.availability, rl.web_url, rs.last_seen_at,
                        rl.origin
                 FROM remote_links rl
                 LEFT JOIN remote_snapshots rs ON rs.link_id = rl.id
                 WHERE rl.site_id = ?1 AND rl.object_type = ?2 AND rl.remote_id = ?3",
                params![site_id, object_type, remote_id],
                |row| {
                    Ok(RemoteLinkRow {
                        id: row.get(0)?,
                        local_task_id: row.get(1)?,
                        site_id: row.get(2)?,
                        object_type: row.get(3)?,
                        remote_id: row.get(4)?,
                        raw_status: row.get(5)?,
                        remote_state: row.get(6)?,
                        availability: row.get(7)?,
                        web_url: row.get(8)?,
                        last_synced_at: row.get(9)?,
                        origin: row.get(10)?,
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn get_link_for_task(&self, task_id: &str) -> Result<Option<RemoteLinkRow>> {
        Ok(self
            .conn
            .query_row(
                "SELECT rl.id, rl.local_task_id, rl.site_id, rl.object_type, rl.remote_id,
                        rl.raw_status, rl.remote_state, rl.availability, rl.web_url, rs.last_seen_at,
                        rl.origin
                 FROM remote_links rl
                 LEFT JOIN remote_snapshots rs ON rs.link_id = rl.id
                 WHERE rl.local_task_id = ?1 ORDER BY rl.updated_at DESC LIMIT 1",
                params![task_id],
                |row| {
                    Ok(RemoteLinkRow {
                        id: row.get(0)?,
                        local_task_id: row.get(1)?,
                        site_id: row.get(2)?,
                        object_type: row.get(3)?,
                        remote_id: row.get(4)?,
                        raw_status: row.get(5)?,
                        remote_state: row.get(6)?,
                        availability: row.get(7)?,
                        web_url: row.get(8)?,
                        last_synced_at: row.get(9)?,
                        origin: row.get(10)?,
                    })
                },
            )
            .optional()?)
    }

    /// 给一批任务附上远端链接摘要（列表/详情徽标）。单条 SQL，避免 N+1。
    /// provider/origin 是真实关联值：来源标识不依赖站点显示名或任务标题。
    pub fn attach_remote_info(&self, tasks: &mut [Task]) {
        if tasks.is_empty() {
            return;
        }
        let ids: Vec<String> = tasks.iter().map(|t| t.id.clone()).collect();
        let placeholders = std::iter::repeat("?")
            .take(ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT rl.local_task_id, rl.site_id, s.name, s.provider, rl.object_type, rl.remote_id,
                    rl.origin, rl.raw_status, rl.remote_state, rl.availability, rl.web_url, rs.last_seen_at
             FROM remote_links rl
             JOIN integration_sites s ON s.id = rl.site_id
             LEFT JOIN remote_snapshots rs ON rs.link_id = rl.id
             WHERE rl.local_task_id IN ({}) AND rl.availability != 'ignored'
             ORDER BY rl.updated_at DESC",
            placeholders
        );
        let mut stmt = match self.conn.prepare(&sql) {
            Ok(s) => s,
            Err(_) => return,
        };
        let rows = stmt.query_map(params_from_iter(ids.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                RemoteLinkInfo {
                    site_id: row.get(1)?,
                    site_name: row.get(2)?,
                    provider: row.get(3)?,
                    object_type: row.get(4)?,
                    remote_id: row.get(5)?,
                    origin: row
                        .get::<_, Option<String>>(6)?
                        .unwrap_or_else(|| "unknown".into()),
                    raw_status: row.get(7)?,
                    remote_state: row
                        .get::<_, Option<String>>(8)?
                        .unwrap_or_else(|| "unknown".into()),
                    availability: row.get(9)?,
                    web_url: row.get(10)?,
                    last_synced_at: row.get(11)?,
                },
            ))
        });
        let mut map: std::collections::HashMap<String, RemoteLinkInfo> =
            std::collections::HashMap::new();
        if let Ok(rows) = rows {
            for row in rows.flatten() {
                map.entry(row.0).or_insert(row.1);
            }
        }
        for task in tasks.iter_mut() {
            if let Some(info) = map.remove(&task.id) {
                task.remote = Some(info);
            }
        }
    }

    fn update_link_state(
        &self,
        link_id: &str,
        raw_status: &str,
        remote_state: &str,
        availability: &str,
        web_url: Option<&str>,
        local_task_id: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE remote_links SET raw_status = ?1, remote_state = ?2, availability = ?3,
                    web_url = COALESCE(?4, web_url),
                    local_task_id = COALESCE(local_task_id, ?5),
                    last_rechecked_at = ?6, last_error = NULL,
                    updated_at = ?6
             WHERE id = ?7",
            params![
                raw_status,
                remote_state,
                availability,
                web_url,
                local_task_id,
                now_rfc3339(),
                link_id
            ],
        )?;
        Ok(())
    }

    /// 本轮已在页面看到该链接（即使远端内容未变），避免同一轮再做一次 GET。
    fn touch_link_observed(&self, link_id: &str) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "UPDATE remote_links SET last_rechecked_at = ?1, updated_at = ?1,
                    availability = CASE WHEN availability = 'inaccessible' THEN 'active' ELSE availability END,
                    last_error = NULL
             WHERE id = ?2",
            params![now, link_id],
        )?;
        Ok(())
    }

    pub(crate) fn snapshot_hash(&self, link_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT content_hash FROM remote_snapshots WHERE link_id = ?1",
                params![link_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    fn upsert_snapshot(
        &self,
        link_id: &str,
        account: Option<&str>,
        remote: &RemoteTaskData,
        remote_state: &str,
        now: &str,
    ) -> Result<()> {
        let base_json = serde_json::to_string(&remote.raw).unwrap_or_else(|_| "{}".into());
        let hash = content_hash(&base_json);
        self.conn.execute(
            "INSERT INTO remote_snapshots
             (link_id, account, base_json, remote_version, remote_updated_at, content_hash, last_seen_at, estimate, consumed, left_hours, raw_status, remote_state)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(link_id) DO UPDATE SET
                account = excluded.account,
                base_json = excluded.base_json,
                remote_updated_at = excluded.remote_updated_at,
                content_hash = excluded.content_hash,
                last_seen_at = excluded.last_seen_at,
                estimate = excluded.estimate,
                consumed = excluded.consumed,
                left_hours = excluded.left_hours,
                raw_status = excluded.raw_status,
                remote_state = excluded.remote_state",
            params![
                link_id,
                account,
                base_json,
                remote.last_edited_date.as_deref(),
                hash,
                now,
                remote.estimate,
                remote.consumed,
                remote.left,
                remote.status.as_str(),
                remote_state
            ],
        )?;
        Ok(())
    }

    fn create_imported_task(
        &self,
        remote: &RemoteTaskData,
        status: TaskStatus,
        now: &str,
        project_id: &str,
        tz: &SiteTimeZone,
        warnings: &mut Vec<String>,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        let title = remote.title.trim();
        let title = if title.is_empty() {
            format!("禅道任务 {}", remote.id)
        } else {
            title.chars().take(500).collect::<String>()
        };
        let (started_at, finished_at, time_spent) = normalized_remote_times(remote, tz, warnings);
        let completed_at = if status == TaskStatus::Completed {
            finished_at
        } else {
            None
        };
        // 同步导入：description 即远端 HTML 原文；同时保留 raw_remote_html 与指纹，
        // 供后续判断“远端是否变化 / 本地是否编辑过”。
        let content_hash =
            crate::services::content::compute_content_hash("html", remote.description.as_deref());
        self.conn.execute(
            "INSERT INTO tasks
             (id, project_id, parent_id, title, description, status, priority, due_date, completed_at,
              started_at, deleted_at, attachments, time_spent, sort_order, created_at, updated_at, revision, personal_note,
              content_format, raw_remote_html, content_hash, last_synced_desc_hash, remote_desc_conflict)
             VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, NULL, ?7, ?8, NULL, NULL, ?9, 0, ?10, ?10, 1, NULL,
                     'html', ?4, ?11, ?11, 0)",
            params![
                id,
                project_id,
                title,
                remote.description.as_deref(),
                status.to_string(),
                project_priority(remote.priority),
                completed_at,
                started_at,
                time_spent,
                now,
                content_hash
            ],
        )?;
        Ok(id)
    }

    fn update_task_from_remote(
        &self,
        task: &Task,
        remote: &RemoteTaskData,
        status: TaskStatus,
        now: &str,
        tz: &SiteTimeZone,
        warnings: &mut Vec<String>,
    ) -> Result<()> {
        let (started_norm, finished_norm, time_spent_norm) =
            normalized_remote_times(remote, tz, warnings);
        let started_at = started_norm.or_else(|| task.started_at.clone());
        let completed_at = if status == TaskStatus::Completed {
            finished_norm.or_else(|| task.completed_at.clone())
        } else {
            None
        };
        let time_spent = time_spent_norm.or(task.time_spent);
        let title = {
            let t = remote.title.trim();
            if t.is_empty() {
                format!("禅道任务 {}", remote.id)
            } else {
                t.chars().take(500).collect::<String>()
            }
        };

        // 正文三态（P-B2）：远端未变不动本地；远端变化且本地未编辑才采用远端；
        // 远端变化且本地已编辑则保留本地，仅更新 raw_remote_html 并标记冲突。
        let remote_hash =
            crate::services::content::compute_content_hash("html", remote.description.as_deref());
        let previous_raw: Option<String> = self
            .conn
            .query_row(
                "SELECT raw_remote_html FROM tasks WHERE id = ?1",
                params![task.id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let remote_changed = match task.last_synced_desc_hash.as_deref() {
            Some(last) => last != remote_hash,
            None => previous_raw.as_deref() != remote.description.as_deref(),
        };
        let local_edited = task.content_format.as_deref() != Some("html")
            || match (&task.content_hash, &task.last_synced_desc_hash) {
                (Some(current), Some(synced)) => current != synced,
                (None, Some(_)) => true,
                _ => false,
            };

        let adopt = remote_changed && !local_edited;
        let conflict = remote_changed && local_edited && remote.description.is_some();
        let description = if adopt {
            remote.description.clone()
        } else {
            task.description.clone()
        };
        let content_format = if adopt {
            Some("html".to_string())
        } else {
            task.content_format.clone()
        };
        let content_hash = if adopt {
            Some(remote_hash.clone())
        } else {
            task.content_hash.clone()
        };
        let conflict_flag = if adopt {
            0
        } else if conflict {
            1
        } else {
            if task.remote_desc_conflict {
                1
            } else {
                0
            }
        };

        self.conn.execute(
            "UPDATE tasks SET title = ?1, description = ?2, status = ?3, priority = ?4,
                    started_at = ?5, completed_at = ?6, time_spent = ?7,
                    raw_remote_html = ?8, content_format = ?9, content_hash = ?10,
                    last_synced_desc_hash = ?11, remote_desc_conflict = ?12,
                    updated_at = ?13, revision = revision + 1
             WHERE id = ?14",
            params![
                title,
                description,
                status.to_string(),
                project_priority(remote.priority),
                started_at,
                completed_at,
                time_spent,
                remote.description.as_deref(),
                content_format,
                content_hash,
                remote_hash,
                conflict_flag,
                now,
                task.id
            ],
        )?;
        Ok(())
    }

    /// 把一条远端任务落库（幂等 upsert）。时间按站点时区归一化；解析失败
    /// 写入 warnings，不用同步时刻补齐。
    pub(crate) fn apply_remote_task(
        &self,
        site: &SiteConfig,
        remote: &RemoteTaskData,
        warnings: &mut Vec<String>,
    ) -> Result<ImportOutcome> {
        let tz = site_timezone(site, warnings);
        let state = remote.derive_state();
        let local_status = state.local_status();
        let now = now_rfc3339();
        let web_url = remote
            .web_url
            .clone()
            .unwrap_or_else(|| build_web_url(&site.base_url, &remote.id));

        let existing = self.find_link(&site.id, "task", &remote.id)?;
        let link_id = match existing.as_ref() {
            Some(row) => row.id.clone(),
            None => {
                let id = Uuid::new_v4().to_string();
                let availability = if local_status.is_some() {
                    "active"
                } else if matches!(
                    state,
                    RemoteTaskState::Cancelled | RemoteTaskState::ClosedCancel
                ) {
                    "cancelled"
                } else {
                    "unknown"
                };
                self.conn.execute(
                    "INSERT INTO remote_links
                     (id, local_task_id, site_id, object_type, remote_id, raw_status, remote_state, availability, web_url, ignored_at, origin, created_at, updated_at)
                     VALUES (?1, NULL, ?2, 'task', ?3, ?4, ?5, ?6, ?7, NULL, 'imported', ?8, ?8)",
                    params![
                        id,
                        site.id,
                        remote.id,
                        remote.status,
                        state.as_str(),
                        availability,
                        web_url,
                        now
                    ],
                )?;
                id
            }
        };

        let row = self
            .find_link(&site.id, "task", &remote.id)?
            .ok_or_else(|| TodoError::DatabaseError(rusqlite::Error::QueryReturnedNoRows))?;
        let raw_json = serde_json::to_string(&remote.raw).unwrap_or_else(|_| "{}".into());
        let new_hash = content_hash(&raw_json);
        let previous_hash = self.snapshot_hash(&link_id)?;
        let snapshot_changed = previous_hash.as_deref() != Some(new_hash.as_str());

        // 本地已删除/永久清理：保持隐藏，不复活。
        if row.availability == "ignored" {
            self.upsert_snapshot(
                &link_id,
                site.account.as_deref(),
                remote,
                state.as_str(),
                &now,
            )?;
            return Ok(ImportOutcome::Hidden);
        }

        if let Some(task_id) = row.local_task_id.clone() {
            let task = self.get_task(&task_id)?;
            if task.deleted_at.is_some() {
                self.update_link_state(
                    &link_id,
                    &remote.status,
                    state.as_str(),
                    "hidden",
                    Some(&web_url),
                    None,
                )?;
                self.upsert_snapshot(
                    &link_id,
                    site.account.as_deref(),
                    remote,
                    state.as_str(),
                    &now,
                )?;
                return Ok(ImportOutcome::Hidden);
            }
            match local_status {
                Some(status) => {
                    if !snapshot_changed {
                        self.upsert_snapshot(
                            &link_id,
                            site.account.as_deref(),
                            remote,
                            state.as_str(),
                            &now,
                        )?;
                        self.touch_link_observed(&link_id)?;
                        return Ok(ImportOutcome::Unchanged);
                    }
                    self.update_task_from_remote(&task, remote, status, &now, &tz, warnings)?;
                    self.update_link_state(
                        &link_id,
                        &remote.status,
                        state.as_str(),
                        "active",
                        Some(&web_url),
                        None,
                    )?;
                    self.upsert_snapshot(
                        &link_id,
                        site.account.as_deref(),
                        remote,
                        state.as_str(),
                        &now,
                    )?;
                    Ok(ImportOutcome::Updated(task_id))
                }
                None => {
                    // 远端取消/未知终结：保留本地任务内容，不投影为完成，也不删除。
                    let availability = if matches!(
                        state,
                        RemoteTaskState::Cancelled | RemoteTaskState::ClosedCancel
                    ) {
                        "cancelled"
                    } else {
                        "unknown"
                    };
                    self.update_link_state(
                        &link_id,
                        &remote.status,
                        state.as_str(),
                        availability,
                        Some(&web_url),
                        None,
                    )?;
                    self.upsert_snapshot(
                        &link_id,
                        site.account.as_deref(),
                        remote,
                        state.as_str(),
                        &now,
                    )?;
                    if !snapshot_changed {
                        self.touch_link_observed(&link_id)?;
                    }
                    Ok(if snapshot_changed {
                        ImportOutcome::SnapshotOnly
                    } else {
                        ImportOutcome::Unchanged
                    })
                }
            }
        } else {
            match local_status {
                Some(status) => {
                    if !snapshot_changed {
                        self.upsert_snapshot(
                            &link_id,
                            site.account.as_deref(),
                            remote,
                            state.as_str(),
                            &now,
                        )?;
                        self.touch_link_observed(&link_id)?;
                        return Ok(ImportOutcome::Unchanged);
                    }
                    let project_id = self.get_default_project_id()?;
                    let task_id = self.create_imported_task(
                        remote,
                        status,
                        &now,
                        &project_id,
                        &tz,
                        warnings,
                    )?;
                    self.update_link_state(
                        &link_id,
                        &remote.status,
                        state.as_str(),
                        "active",
                        Some(&web_url),
                        Some(&task_id),
                    )?;
                    self.upsert_snapshot(
                        &link_id,
                        site.account.as_deref(),
                        remote,
                        state.as_str(),
                        &now,
                    )?;
                    Ok(ImportOutcome::Created(task_id))
                }
                None => {
                    let availability = if matches!(
                        state,
                        RemoteTaskState::Cancelled | RemoteTaskState::ClosedCancel
                    ) {
                        "cancelled"
                    } else {
                        "unknown"
                    };
                    self.update_link_state(
                        &link_id,
                        &remote.status,
                        state.as_str(),
                        availability,
                        Some(&web_url),
                        None,
                    )?;
                    self.upsert_snapshot(
                        &link_id,
                        site.account.as_deref(),
                        remote,
                        state.as_str(),
                        &now,
                    )?;
                    if !snapshot_changed {
                        self.touch_link_observed(&link_id)?;
                    }
                    Ok(if snapshot_changed {
                        ImportOutcome::SnapshotOnly
                    } else {
                        ImportOutcome::Unchanged
                    })
                }
            }
        }
    }

    /// 把已有本地任务绑定到远端（不创建远端任务）。
    /// `origin` 记录本次关联的建立方式：publish 路径传 "published"，
    /// 手动绑定路径传 "bound"；导入路径不经过这里。
    pub(crate) fn bind_task_to_remote(
        &self,
        task_id: &str,
        site: &SiteConfig,
        remote: &RemoteTaskData,
        origin: &str,
    ) -> Result<String> {
        let state = remote.derive_state();
        let now = now_rfc3339();
        let web_url = remote
            .web_url
            .clone()
            .unwrap_or_else(|| build_web_url(&site.base_url, &remote.id));

        let existing = self.find_link(&site.id, "task", &remote.id)?;
        let link_id = match existing {
            Some(row) => {
                if let Some(other) = row.local_task_id.as_deref() {
                    if other != task_id {
                        return Err(TodoError::Conflict(format!(
                            "远端任务 {} 已绑定到本地任务 {}",
                            remote.id, other
                        )));
                    }
                }
                // 只有真正重建关联（原来未关联/曾被解除忽略）才写入本次的 origin；
                // 对已挂在同一任务上的活跃/不可访问链接重复绑定是刷新，不是重建，
                // 不能把「同步导入」等既有来源改写成「手动绑定」。
                let origin_value = if row.local_task_id.as_deref() == Some(task_id)
                    && row.availability != "ignored"
                {
                    row.origin
                } else {
                    Some(origin.to_string())
                };
                self.conn.execute(
                    "UPDATE remote_links SET local_task_id = ?1, raw_status = ?2, remote_state = ?3,
                            availability = 'active', web_url = ?4, last_rechecked_at = ?5,
                            last_error = NULL, origin = ?6, updated_at = ?5 WHERE id = ?7",
                    params![
                        task_id,
                        remote.status,
                        state.as_str(),
                        web_url,
                        now,
                        origin_value,
                        row.id
                    ],
                )?;
                row.id
            }
            None => {
                let id = Uuid::new_v4().to_string();
                self.conn.execute(
                    "INSERT INTO remote_links
                     (id, local_task_id, site_id, object_type, remote_id, raw_status, remote_state, availability, web_url, ignored_at, last_rechecked_at, last_error, origin, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 'task', ?4, ?5, ?6, 'active', ?7, NULL, ?8, NULL, ?9, ?8, ?8)",
                    params![
                        id,
                        task_id,
                        site.id,
                        remote.id,
                        remote.status,
                        state.as_str(),
                        web_url,
                        now,
                        origin
                    ],
                )?;
                id
            }
        };
        self.upsert_snapshot(
            &link_id,
            site.account.as_deref(),
            remote,
            state.as_str(),
            &now,
        )?;
        Ok(link_id)
    }

    pub fn count_remote_links(&self) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM remote_links WHERE local_task_id IS NOT NULL AND availability != 'ignored'",
            [],
            |row| row.get(0),
        )?)
    }

    /// 待按 ID 重核的已映射对象，按“最久未被观察”优先，最多 `limit` 条。
    /// tombstone（本地永久清理）不在其中，避免复活。
    pub(crate) fn list_recheck_candidates(
        &self,
        site_id: &str,
        observed_before: &str,
        limit: u32,
    ) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, remote_id FROM remote_links
             WHERE site_id = ?1 AND local_task_id IS NOT NULL AND availability != 'ignored'
               AND (last_rechecked_at IS NULL OR last_rechecked_at < ?2)
             ORDER BY last_rechecked_at ASC, updated_at ASC, id ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![site_id, observed_before, limit.max(0) as i64],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub(crate) fn count_recheck_candidates(
        &self,
        site_id: &str,
        observed_before: &str,
    ) -> Result<u64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM remote_links
             WHERE site_id = ?1 AND local_task_id IS NOT NULL AND availability != 'ignored'
               AND (last_rechecked_at IS NULL OR last_rechecked_at < ?2)",
            params![site_id, observed_before],
            |row| row.get(0),
        )?)
    }

    /// 记录一次重核尝试（无论成功或失败），用于公平轮转。
    pub(crate) fn mark_link_rechecked(&self, link_id: &str) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "UPDATE remote_links SET last_rechecked_at = ?1, updated_at = ?1,
                    availability = CASE WHEN availability = 'inaccessible' THEN 'active' ELSE availability END,
                    last_error = NULL
             WHERE id = ?2",
            params![now, link_id],
        )?;
        Ok(())
    }

    /// 权限/不可访问：标记 link inaccessible，保留本地内容，不认作删除。
    pub(crate) fn mark_link_inaccessible(&self, link_id: &str, error: &str) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "UPDATE remote_links SET availability = 'inaccessible', last_error = ?1,
                    last_rechecked_at = ?2, updated_at = ?2 WHERE id = ?3",
            params![error, now, link_id],
        )?;
        Ok(())
    }

    // ---------- 同步检查点与作业 ----------

    pub fn get_checkpoint(
        &self,
        scope_id: &str,
    ) -> Result<Option<(Option<String>, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT last_success_at, last_full_scan_at FROM sync_checkpoints WHERE scope_id = ?1",
                params![scope_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }

    pub fn record_sync_success(&self, scope_id: &str, full_scan: bool) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "INSERT INTO sync_checkpoints (scope_id, cursor_json, last_success_at, last_full_scan_at, last_error, updated_at)
             VALUES (?1, NULL, ?2, ?3, NULL, ?2)
             ON CONFLICT(scope_id) DO UPDATE SET
                last_success_at = excluded.last_success_at,
                last_full_scan_at = COALESCE(excluded.last_full_scan_at, sync_checkpoints.last_full_scan_at),
                last_error = NULL,
                updated_at = excluded.updated_at",
            params![scope_id, now, if full_scan { Some(now.clone()) } else { None }],
        )?;
        Ok(())
    }

    pub fn record_sync_error(&self, scope_id: &str, error: &str) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "INSERT INTO sync_checkpoints (scope_id, cursor_json, last_success_at, last_full_scan_at, last_error, updated_at)
             VALUES (?1, NULL, NULL, NULL, ?2, ?3)
             ON CONFLICT(scope_id) DO UPDATE SET last_error = excluded.last_error, updated_at = excluded.updated_at",
            params![scope_id, error, now],
        )?;
        Ok(())
    }

    pub fn get_last_error(&self, scope_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT last_error FROM sync_checkpoints WHERE scope_id = ?1",
                params![scope_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn create_sync_job(
        &self,
        scope: &SyncScope,
        mode: &str,
        data_space_id: &str,
        generation: u64,
    ) -> Result<String> {
        let id = Uuid::new_v4().to_string();
        self.conn.execute(
            "INSERT INTO sync_jobs (id, scope_id, site_id, state, mode, started_at, pages_done, tasks_seen, tasks_created, tasks_updated, tasks_skipped, complete, data_space_id, generation)
             VALUES (?1, ?2, ?3, 'running', ?4, ?5, 0, 0, 0, 0, 0, 0, ?6, ?7)",
            params![id, scope.id, scope.site_id, mode, now_rfc3339(), data_space_id, generation as i64],
        )?;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_sync_job_progress(
        &self,
        job_id: &str,
        pages_done: u32,
        pages_total: Option<u32>,
        seen: u64,
        created: u64,
        updated: u64,
        skipped: u64,
        snapshot_updates: u64,
        warnings: &[String],
        recheck_checked: u64,
        recheck_pending: u64,
    ) -> Result<()> {
        let warnings_json = serde_json::to_string(warnings).unwrap_or_else(|_| "[]".into());
        self.conn.execute(
            "UPDATE sync_jobs SET pages_done = ?1, pages_total = ?2, tasks_seen = ?3,
                    tasks_created = ?4, tasks_updated = ?5, tasks_skipped = ?6,
                    snapshot_updates = ?7, warnings_json = ?8,
                    recheck_checked = ?9, recheck_pending = ?10 WHERE id = ?11",
            params![
                pages_done,
                pages_total.map(|v| v as i64),
                seen as i64,
                created as i64,
                updated as i64,
                skipped as i64,
                snapshot_updates as i64,
                warnings_json,
                recheck_checked as i64,
                recheck_pending as i64,
                job_id
            ],
        )?;
        Ok(())
    }

    pub fn finish_sync_job(
        &self,
        job_id: &str,
        state: &str,
        complete: bool,
        error: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE sync_jobs SET state = ?1, complete = ?2, last_error = ?3, finished_at = ?4 WHERE id = ?5",
            params![state, if complete { 1 } else { 0 }, error, now_rfc3339(), job_id],
        )?;
        Ok(())
    }

    /// 打开数据库时把上次进程中断留下的 running 作业标为 partial，
    /// 不再假装它还在运行。
    pub fn recover_interrupted_jobs(&self) -> Result<u64> {
        let affected = self.conn.execute(
            "UPDATE sync_jobs SET state = 'partial', complete = 0,
                    last_error = COALESCE(last_error, '进程中断或切库，作业未完成'),
                    finished_at = COALESCE(finished_at, ?1)
             WHERE state = 'running'",
            params![now_rfc3339()],
        )?;
        Ok(affected as u64)
    }

    pub fn last_sync_job(&self, scope_id: &str) -> Result<Option<serde_json::Value>> {
        let row: Option<String> = self
            .conn
            .query_row(
                "SELECT json_object(
                    'job_id', id, 'scope_id', scope_id, 'site_id', site_id, 'state', state,
                    'mode', mode, 'started_at', started_at, 'finished_at', finished_at,
                    'pages_total', pages_total, 'pages_done', pages_done,
                    'tasks_seen', tasks_seen, 'tasks_created', tasks_created,
                    'tasks_updated', tasks_updated, 'tasks_skipped', tasks_skipped,
                    'snapshot_updates', snapshot_updates,
                    'warnings', json(COALESCE(warnings_json, '[]')),
                    'recheck_checked', recheck_checked,
                    'recheck_pending', recheck_pending,
                    'complete', CASE WHEN complete = 1 THEN json('true') ELSE json('false') END,
                    'last_error', last_error,
                    'data_space_id', data_space_id, 'generation', generation,
                    'last_success_at', NULL)
                 FROM sync_jobs WHERE scope_id = ?1 ORDER BY started_at DESC LIMIT 1",
                params![scope_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(row.and_then(|s| serde_json::from_str(&s).ok()))
    }

    // ---------- 发布预览 / outbox / 操作 ----------

    pub fn save_preview(&self, preview: &PublishPreview) -> Result<()> {
        let payload = serde_json::to_string(&preview.normalized_payload)
            .map_err(|e| TodoError::ValidationError(e.to_string()))?;
        let missing =
            serde_json::to_string(&preview.missing_fields).unwrap_or_else(|_| "[]".into());
        let warnings = serde_json::to_string(&preview.warnings).unwrap_or_else(|_| "[]".into());
        self.conn.execute(
            "INSERT INTO publish_previews (id, task_id, site_id, execution_id, task_revision, payload_hash, payload_json, missing_fields_json, warnings_json, expires_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET task_revision = excluded.task_revision, payload_hash = excluded.payload_hash, payload_json = excluded.payload_json,
                missing_fields_json = excluded.missing_fields_json, warnings_json = excluded.warnings_json,
                expires_at = excluded.expires_at",
            params![
                preview.preview_id,
                preview.task_id,
                preview.site_id,
                preview.execution_id,
                preview.task_revision,
                preview.preview_hash,
                payload,
                missing,
                warnings,
                preview.expires_at,
                now_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn get_preview(&self, id: &str) -> Result<Option<PublishPreview>> {
        let row = self
            .conn
            .query_row(
                "SELECT id, payload_hash, task_id, site_id, execution_id, task_revision, payload_json, missing_fields_json, warnings_json, expires_at
                 FROM publish_previews WHERE id = ?1",
                params![id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, i64>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            id,
            hash,
            task_id,
            site_id,
            execution_id,
            task_revision,
            payload,
            missing,
            warnings,
            expires_at,
        )) = row
        else {
            return Ok(None);
        };
        let normalized_payload = serde_json::from_str(&payload)
            .map_err(|e| TodoError::ValidationError(format!("发布预览损坏：{e}")))?;
        Ok(Some(PublishPreview {
            preview_id: id,
            preview_hash: hash,
            task_id,
            task_revision,
            site_id,
            execution_id,
            expires_at,
            missing_fields: serde_json::from_str(&missing).unwrap_or_default(),
            warnings: serde_json::from_str(&warnings).unwrap_or_default(),
            required_scope: vec!["zentao:publish".into()],
            normalized_payload,
        }))
    }

    pub fn delete_expired_previews(&self) -> Result<()> {
        self.conn.execute(
            "DELETE FROM publish_previews WHERE expires_at < ?1",
            params![now_rfc3339()],
        )?;
        Ok(())
    }

    pub(crate) fn find_outbox_by_key(
        &self,
        space_id: &str,
        key: &str,
    ) -> Result<Option<OutboxRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM publish_outbox WHERE space_id = ?1 AND idempotency_key = ?2",
                    Self::OUTBOX_COLUMNS
                ),
                params![space_id, key],
                Self::map_outbox,
            )
            .optional()?)
    }

    pub(crate) fn find_active_outbox_for_task(
        &self,
        space_id: &str,
        task_id: &str,
    ) -> Result<Option<OutboxRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM publish_outbox
                     WHERE space_id = ?1 AND task_id = ?2 AND state IN ('pending','sending','unknown')
                     ORDER BY created_at DESC LIMIT 1",
                    Self::OUTBOX_COLUMNS
                ),
                params![space_id, task_id],
                Self::map_outbox,
            )
            .optional()?)
    }

    pub(crate) fn get_outbox(&self, operation_id: &str) -> Result<Option<OutboxRow>> {
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT {} FROM publish_outbox WHERE operation_id = ?1",
                    Self::OUTBOX_COLUMNS
                ),
                params![operation_id],
                Self::map_outbox,
            )
            .optional()?)
    }

    const OUTBOX_COLUMNS: &'static str = "operation_id, space_id, task_id, site_id, idempotency_key, payload_hash, payload_json, expected_revision, state, attempts, remote_id, remote_web_url, last_error, resolved_at, resolved_by, resolution_reason, supersedes_operation_id";

    fn map_outbox(row: &rusqlite::Row) -> rusqlite::Result<OutboxRow> {
        Ok(OutboxRow {
            operation_id: row.get(0)?,
            space_id: row.get(1)?,
            task_id: row.get(2)?,
            site_id: row.get(3)?,
            idempotency_key: row.get(4)?,
            payload_hash: row.get(5)?,
            payload_json: row.get(6)?,
            expected_revision: row.get(7)?,
            state: row.get(8)?,
            attempts: row.get(9)?,
            remote_id: row.get(10)?,
            remote_web_url: row.get(11)?,
            last_error: row.get(12)?,
            resolved_at: row.get(13)?,
            resolved_by: row.get(14)?,
            resolution_reason: row.get(15)?,
            supersedes_operation_id: row.get(16)?,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_outbox(
        &self,
        operation_id: &str,
        space_id: &str,
        task_id: &str,
        site_id: &str,
        scope_id: Option<&str>,
        idempotency_key: &str,
        payload_hash: &str,
        payload_json: &str,
        expected_revision: Option<i64>,
        supersedes_operation_id: Option<&str>,
    ) -> Result<()> {
        let now = now_rfc3339();
        let _ = scope_id;
        self.conn.execute(
            "INSERT INTO publish_outbox
             (operation_id, space_id, task_id, site_id, scope_id, idempotency_key, payload_hash, payload_json, expected_revision, state, attempts, created_at, updated_at, supersedes_operation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', 0, ?10, ?10, ?11)",
            params![
                operation_id,
                space_id,
                task_id,
                site_id,
                scope_id,
                idempotency_key,
                payload_hash,
                payload_json,
                expected_revision,
                now,
                supersedes_operation_id
            ],
        )?;
        Ok(())
    }

    pub fn update_outbox(
        &self,
        operation_id: &str,
        state: &str,
        attempts: i64,
        remote_id: Option<&str>,
        web_url: Option<&str>,
        last_error: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE publish_outbox SET state = ?1, attempts = ?2,
                    remote_id = COALESCE(?3, remote_id), remote_web_url = COALESCE(?4, remote_web_url),
                    last_error = ?5, updated_at = ?6
             WHERE operation_id = ?7",
            params![state, attempts, remote_id, web_url, last_error, now_rfc3339(), operation_id],
        )?;
        Ok(())
    }

    /// 同一任务最近一次被人工解除的 unknown 操作（用于新操作的“取代”链）。
    pub(crate) fn latest_resolved_operation_for_task(
        &self,
        space_id: &str,
        task_id: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT operation_id FROM publish_outbox
                 WHERE space_id = ?1 AND task_id = ?2 AND state = 'resolved'
                 ORDER BY updated_at DESC LIMIT 1",
                params![space_id, task_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// 人工确认“远端未创建”后解除 unknown 操作。
    /// 只允许 unknown → resolved；sending/pending/succeeded/failed 一律拒绝。
    /// 对已 resolved 的重复调用是幂等的，直接返回原操作。
    pub(crate) fn resolve_unknown_operation(
        &self,
        operation_id: &str,
        reason: &str,
        actor: &str,
    ) -> Result<OperationInfo> {
        let tx = self.conn.unchecked_transaction()?;
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT state, task_id FROM publish_outbox WHERE operation_id = ?1",
                params![operation_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((state, _task_id)) = row else {
            return Err(TodoError::NotFound(format!("操作 {} 不存在", operation_id)));
        };
        if state == "resolved" {
            drop(tx);
            return self
                .get_operation(operation_id)?
                .ok_or_else(|| TodoError::NotFound(format!("操作 {} 不存在", operation_id)));
        }
        if state != "unknown" {
            return Err(TodoError::Conflict(format!(
                "只能解除 unknown 操作；当前状态为 {}",
                state
            )));
        }

        let now = now_rfc3339();
        let affected = tx.execute(
            "UPDATE publish_outbox
             SET state = 'resolved', resolved_at = ?1, resolved_by = ?2,
                 resolution_reason = ?3, updated_at = ?1
             WHERE operation_id = ?4 AND state = 'unknown'",
            params![now, actor, reason, operation_id],
        )?;
        if affected != 1 {
            return Err(TodoError::Conflict(
                "操作状态在解除过程中发生变化，请刷新后重试".into(),
            ));
        }
        tx.execute(
            "UPDATE operations
             SET status = 'resolved', resolved_at = ?1, resolved_by = ?2,
                 resolution_reason = ?3, next_action = 'prepare_new_preview', updated_at = ?1
             WHERE id = ?4 AND status = 'unknown'",
            params![now, actor, reason, operation_id],
        )?;
        tx.commit()?;

        self.get_operation(operation_id)?
            .ok_or_else(|| TodoError::NotFound(format!("操作 {} 不存在", operation_id)))
    }

    /// 启动时把上次进程中断时仍处于 sending 的 outbox 标为 unknown，
    /// 避免重启后盲目重发。
    pub fn recover_interrupted_outbox(&self) -> Result<u64> {
        let affected = self.conn.execute(
            "UPDATE publish_outbox SET state = 'unknown',
                    last_error = COALESCE(last_error, '进程中断，远端结果未知'),
                    updated_at = ?1
             WHERE state = 'sending'",
            params![now_rfc3339()],
        )?;
        Ok(affected as u64)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_operation(
        &self,
        id: &str,
        kind: &str,
        status: &str,
        task_id: Option<&str>,
        site_id: Option<&str>,
        remote_id: Option<&str>,
        request_json: Option<&str>,
        result_json: Option<&str>,
        error_code: Option<&str>,
        error_message: Option<&str>,
        retryable: bool,
        next_action: Option<&str>,
    ) -> Result<()> {
        let now = now_rfc3339();
        self.conn.execute(
            "INSERT INTO operations
             (id, kind, status, task_id, site_id, remote_id, request_json, result_json, error_code, error_message, retryable, next_action, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)
             ON CONFLICT(id) DO UPDATE SET
                status = excluded.status, remote_id = COALESCE(excluded.remote_id, operations.remote_id),
                result_json = COALESCE(excluded.result_json, operations.result_json),
                error_code = excluded.error_code, error_message = excluded.error_message,
                retryable = excluded.retryable, next_action = excluded.next_action,
                updated_at = excluded.updated_at",
            params![
                id,
                kind,
                status,
                task_id,
                site_id,
                remote_id,
                request_json,
                result_json,
                error_code,
                error_message,
                if retryable { 1 } else { 0 },
                next_action,
                now
            ],
        )?;
        Ok(())
    }

    pub fn get_operation(&self, id: &str) -> Result<Option<OperationInfo>> {
        let row = self
            .conn
            .query_row(
                "SELECT o.id, o.kind, o.status, o.task_id, o.site_id, COALESCE(o.remote_id, ob.remote_id),
                        COALESCE(ob.remote_web_url, NULL), o.error_code, o.error_message, o.retryable,
                        o.next_action, o.result_json, o.created_at, o.updated_at,
                        COALESCE(o.resolved_at, ob.resolved_at),
                        COALESCE(o.resolved_by, ob.resolved_by),
                        COALESCE(o.resolution_reason, ob.resolution_reason),
                        COALESCE(o.supersedes_operation_id, ob.supersedes_operation_id)
                 FROM operations o LEFT JOIN publish_outbox ob ON ob.operation_id = o.id
                 WHERE o.id = ?1",
                params![id],
                |row| {
                    Ok(OperationInfo {
                        operation_id: row.get(0)?,
                        kind: row.get(1)?,
                        status: row.get(2)?,
                        task_id: row.get(3)?,
                        site_id: row.get(4)?,
                        remote_id: row.get(5)?,
                        web_url: row.get(6)?,
                        error_code: row.get(7)?,
                        error_message: row.get(8)?,
                        retryable: row.get::<_, i32>(9)? == 1,
                        next_action: row.get(10)?,
                        result: row
                            .get::<_, Option<String>>(11)?
                            .and_then(|s| serde_json::from_str(&s).ok()),
                        created_at: row.get(12)?,
                        updated_at: row.get(13)?,
                        resolved_at: row.get(14)?,
                        resolved_by: row.get(15)?,
                        resolution_reason: row.get(16)?,
                        supersedes_operation_id: row.get(17)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_operations(&self, limit: u32) -> Result<Vec<OperationInfo>> {
        let mut stmt = self.conn.prepare(
            "SELECT o.id, o.kind, o.status, o.task_id, o.site_id, COALESCE(o.remote_id, ob.remote_id),
                    ob.remote_web_url, o.error_code, o.error_message, o.retryable, o.next_action,
                    o.result_json, o.created_at, o.updated_at,
                    COALESCE(o.resolved_at, ob.resolved_at),
                    COALESCE(o.resolved_by, ob.resolved_by),
                    COALESCE(o.resolution_reason, ob.resolution_reason),
                    COALESCE(o.supersedes_operation_id, ob.supersedes_operation_id)
             FROM operations o LEFT JOIN publish_outbox ob ON ob.operation_id = o.id
             ORDER BY o.updated_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.clamp(1, 200)], |row| {
            Ok(OperationInfo {
                operation_id: row.get(0)?,
                kind: row.get(1)?,
                status: row.get(2)?,
                task_id: row.get(3)?,
                site_id: row.get(4)?,
                remote_id: row.get(5)?,
                web_url: row.get(6)?,
                error_code: row.get(7)?,
                error_message: row.get(8)?,
                retryable: row.get::<_, i32>(9)? == 1,
                next_action: row.get(10)?,
                result: row
                    .get::<_, Option<String>>(11)?
                    .and_then(|s| serde_json::from_str(&s).ok()),
                created_at: row.get(12)?,
                updated_at: row.get(13)?,
                resolved_at: row.get(14)?,
                resolved_by: row.get(15)?,
                resolution_reason: row.get(16)?,
                supersedes_operation_id: row.get(17)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn lookup_idempotency(
        &self,
        space_id: &str,
        key: &str,
    ) -> Result<Option<(String, String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT scope, payload_hash, entity_id FROM idempotency_keys WHERE space_id = ?1 AND key = ?2",
                params![space_id, key],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    }

    pub fn insert_idempotency(
        &self,
        space_id: &str,
        key: &str,
        scope: &str,
        payload_hash: &str,
        entity_id: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO idempotency_keys (space_id, key, scope, payload_hash, entity_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![space_id, key, scope, payload_hash, entity_id, now_rfc3339()],
        )?;
        Ok(())
    }

    /// 清理所有含附件的任务，返回更新条数（不用于常规路径）。
    pub fn count_linked_tasks(&self) -> Result<u64> {
        self.count_remote_links()
    }

    /// 便于测试/诊断：当前预览是否过期。
    pub fn preview_exists(&self, id: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM publish_previews WHERE id = ?1 AND expires_at >= ?2",
            params![id, now_rfc3339()],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }
}

/// 供服务层生成预览 ID 时使用。
pub(crate) fn new_id() -> String {
    Uuid::new_v4().to_string()
}

/// 把 `PreparePublishInput` 的可空字段整理成稳定比较用的 hash 输入。
pub(crate) fn publish_payload_hash(payload: &serde_json::Value) -> String {
    content_hash(&serde_json::to_string(payload).unwrap_or_default())
}
