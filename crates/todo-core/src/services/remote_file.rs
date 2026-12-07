//! 禅道站内图片的受控按需读取与缓存。
//!
//! 边界（见 item114 任务书）：
//! - 唯一入口是 `fetch_task_attachment(task_id, attachment_id)`：只接受某个任务
//!   正文/附件清单里真实存在的站内图片，绝不接受任意 URL 或裸 fileID；
//! - 只向已配置且启用的站点发起固定 API 路径请求，适配器负责不跟随重定向、
//!   不把凭据发往其他 origin；本层再做内容类型、文件魔数、大小与状态校验；
//! - 缓存按数据空间与站点隔离，文件名不透明、原子写入，失败不留半文件；
//! - 网络调用绝不持有数据库锁；提交缓存前复核 generation，切库后在途结果不写新库。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::error::TodoError;
use crate::integrations::{AdapterError, RemoteFileMetadata};
use crate::models::integration::{RemoteFileCacheRecord, SiteConfig};
use crate::services::content;
use crate::services::{ServiceError, ServiceResult, WorkManagerService};
use crate::storage::db::Database;

/// 单次按需读取默认上限 2 MiB，硬上限 5 MiB（与既有 MCP 本地图片口径一致）。
pub const DEFAULT_MAX_BYTES: u64 = 2 * 1024 * 1024;
pub const HARD_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// 缓存有效期 7 天；过期只影响是否直接复用，不在读取时静默返回旧内容。
pub const CACHE_TTL_SECS: i64 = 7 * 24 * 60 * 60;
/// 缓存总容量上限（当前数据空间）；超出后按抓取时间从旧到新清理。
pub const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_CACHE_FILES: usize = 256;
const FETCH_TIMEOUT_MS: u64 = 20_000;

/// 成功读取到的一张站内图片。`data` 交给 MCP image content / Tauri 命令，
/// 不进入 `wm_get_task` 等列表或默认详情。
#[derive(Clone, Debug)]
pub struct FetchedAttachment {
    pub task_id: String,
    pub attachment_id: String,
    pub site_id: String,
    pub file_id: String,
    pub mime: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub from_cache: bool,
    /// `cached`（命中本地缓存）或 `downloaded`（本次拉取）。
    pub read_state: String,
    /// 本次交付实际使用的登录主体 key（`account@normalizedServer`，不含 token）。
    pub principal_key: String,
    pub data: Vec<u8>,
}

/// Tauri 命令返回给页面的结构（base64 仅用于本次按需展示，不超过字节上限）。
#[derive(Clone, Debug, Serialize)]
pub struct FetchedAttachmentView {
    pub task_id: String,
    pub attachment_id: String,
    pub site_id: String,
    pub file_id: String,
    pub mime: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub from_cache: bool,
    pub read_state: String,
    pub data_base64: String,
}

impl FetchedAttachment {
    pub fn to_view(&self) -> FetchedAttachmentView {
        FetchedAttachmentView {
            task_id: self.task_id.clone(),
            attachment_id: self.attachment_id.clone(),
            site_id: self.site_id.clone(),
            file_id: self.file_id.clone(),
            mime: self.mime.clone(),
            size_bytes: self.size_bytes,
            sha256: self.sha256.clone(),
            from_cache: self.from_cache,
            read_state: self.read_state.clone(),
            data_base64: base64_encode(&self.data),
        }
    }
}

impl WorkManagerService {
    /// 按需读取某个任务里的禅道站内图片。
    ///
    /// 每次交付（包括缓存命中）都先用当前登录主体回源校验文件元数据与任务归属；
    /// 401/403/404 会使相关缓存失效，网络失败不交付旧字节。默认 fail-closed。
    pub fn fetch_task_attachment(
        &self,
        task_id: &str,
        attachment_id: &str,
        max_bytes: Option<u64>,
    ) -> ServiceResult<FetchedAttachment> {
        let limit = max_bytes
            .unwrap_or(DEFAULT_MAX_BYTES)
            .clamp(1, HARD_MAX_BYTES);

        let (space_before, generation_before) = self.space_identity();
        let site_revision_before = self.site_revision();

        // 1) 只允许任务内容视图里真实存在的站内附件。
        let source = self.with_db(|db| db.load_content_source(task_id))?;
        let view = content::derive_view(&source, false);
        let attachment = view
            .attachments
            .iter()
            .find(|a| a.id == attachment_id)
            .cloned()
            .ok_or_else(|| {
                ServiceError::not_found(format!("附件 {} 不存在或不属于该任务", attachment_id))
            })?;
        if attachment.source != "zentao" {
            return Err(ServiceError::validation(
                "只有禅道站内图片需要远端读取；本地图片/外链请走既有通道",
            )
            .next("use_attachment_metadata"));
        }
        let site_id = attachment
            .site_id
            .clone()
            .ok_or_else(|| ServiceError::validation("附件缺少站点信息"))?;
        let file_id = attachment
            .file_id
            .clone()
            .ok_or_else(|| ServiceError::validation("附件缺少 fileID"))?;
        if file_id.is_empty() || !file_id.chars().all(|c| c.is_ascii_digit()) {
            return Err(ServiceError::validation("fileID 非法"));
        }
        // 与附件 site_id 来自同一条 remote_link 的远端任务 ID，避免多站点链接错配。
        let remote_id = source
            .remote_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_string())
            .ok_or_else(|| {
                ServiceError::forbidden("该任务缺少可核验的远端任务 ID，不能读取站内图片")
            })?;

        // 2) 站点必须存在且启用；origin 与缓存记录必须严格一致。
        let site = self.with_db(|db| db.get_site(&site_id))?;
        if !site.enabled {
            return Err(ServiceError::forbidden("站点已停用，不能读取远端图片").next("enable_site"));
        }
        let origin = content::site_origin(&site.base_url)
            .ok_or_else(|| ServiceError::validation("站点 base_url 非法（只支持 http/https）"))?;
        let expected_site = site.clone();

        // 3) 每次交付前按当前登录主体回源校验元数据（默认 fail-closed）。
        let timeout = Duration::from_millis(FETCH_TIMEOUT_MS);
        let probe = match self.adapter().fetch_file_metadata(&site, &file_id, timeout) {
            Ok(probe) => probe,
            Err(err) => {
                let mapped = map_adapter_error(err);
                if metadata_error_invalidates_cache(&mapped.code) {
                    self.invalidate_cache_for_request(
                        &site_id,
                        &file_id,
                        &space_before,
                        generation_before,
                        site_revision_before,
                    )?;
                } else {
                    self.ensure_identity_and_revision(
                        &space_before,
                        generation_before,
                        site_revision_before,
                    )?;
                }
                return Err(mapped);
            }
        };
        // 元数据 200 不代表归属正确：必须能证明属于当前远端任务。
        if let Err(err) = validate_attachment_relation(&probe.metadata, &remote_id, &file_id) {
            return Err(err);
        }
        // 回源期间站点/空间变化：不要交付旧身份结果。
        self.verify_site_and_identity(
            &site_id,
            &expected_site,
            &space_before,
            generation_before,
            site_revision_before,
        )?;
        let principal = probe.principal;

        // 4) 缓存命中：主体、归属、origin、有效期、大小与文件指纹全部一致才复用；
        //    读取在锁内完成，返回前再做一次站点/空间校验。
        let previous_record = self.with_db(|db| db.get_remote_file_cache(&site_id, &file_id))?;
        if let Some(record) = &previous_record {
            let principal_same = record.principal_key.as_deref() == Some(principal.key.as_str());
            let object_same = record.object_type.as_deref()
                == probe.metadata.object_type.as_deref()
                && record.object_id.as_deref() == probe.metadata.object_id.as_deref();
            let cache_candidate = record.site_origin == origin
                && !is_record_expired(record)
                && principal_same
                && object_same
                && record.size_bytes <= limit;
            if cache_candidate {
                if let Some(bytes) = self.read_cached_checked(
                    record,
                    &expected_site,
                    &space_before,
                    generation_before,
                    site_revision_before,
                    limit,
                )? {
                    return Ok(FetchedAttachment {
                        task_id: task_id.to_string(),
                        attachment_id: attachment_id.to_string(),
                        site_id,
                        file_id,
                        mime: record.mime.clone(),
                        size_bytes: record.size_bytes,
                        sha256: record.sha256.clone(),
                        from_cache: true,
                        read_state: "cached".into(),
                        principal_key: principal.key,
                        data: bytes,
                    });
                }
            } else if !principal_same {
                // 登录主体已变化：旧主体的缓存不得继续服务；按新授权重新拉取。
                self.invalidate_cache_entry_in_space(&site_id, &file_id, &space_before)?;
            }
        }

        // 5) 下载：显式使用与元数据校验相同的 profile key，避免中途换默认账号。
        let fetch_guard = self
            .remote_file_fetch_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let fetched =
            match self
                .adapter()
                .fetch_file(&site, &file_id, limit, timeout, Some(&principal.key))
            {
                Ok(fetched) => fetched,
                Err(err) => {
                    let mapped = map_adapter_error(err);
                    if metadata_error_invalidates_cache(&mapped.code) {
                        let _ = self.invalidate_cache_for_request(
                            &site_id,
                            &file_id,
                            &space_before,
                            generation_before,
                            site_revision_before,
                        );
                    }
                    return Err(mapped);
                }
            };
        drop(fetch_guard);
        let (mime, ext) = validate_response(
            fetched.status,
            fetched.content_type.as_deref(),
            &fetched.bytes,
            limit,
        )?;
        let sha256 = sha256_hex(&fetched.bytes);

        // 6) 写缓存与交付：与 site revision / generation / 站点指纹在同一把锁内复核。
        let now = Utc::now();
        let cache_key = format!("{}-{}.{}", file_id, &sha256[..16.min(sha256.len())], ext);
        let record = RemoteFileCacheRecord {
            site_id: site_id.clone(),
            file_id: file_id.clone(),
            local_task_id: Some(task_id.to_string()),
            object_type: probe.metadata.object_type.clone(),
            object_id: probe.metadata.object_id.clone(),
            mime: mime.to_string(),
            size_bytes: fetched.bytes.len() as u64,
            sha256: sha256.clone(),
            cache_key,
            source: "zentao".into(),
            read_state: "cached".into(),
            site_origin: origin,
            principal_key: Some(principal.key.clone()),
            principal_account: Some(principal.account.clone()),
            fetched_at: now.to_rfc3339(),
            expires_at: Some((now + chrono::Duration::seconds(CACHE_TTL_SECS)).to_rfc3339()),
            last_verified_at: Some(now.to_rfc3339()),
        };
        // 返回值为 false 表示缓存写失败（不影响本次交付）；站点/空间变化则返回错误。
        let _ = self.persist_cache_checked(
            &site_id,
            &expected_site,
            &space_before,
            generation_before,
            site_revision_before,
            &record,
            &fetched.bytes,
            previous_record.as_ref(),
        )?;
        self.cleanup_remote_file_cache_best_effort();

        Ok(FetchedAttachment {
            task_id: task_id.to_string(),
            attachment_id: attachment_id.to_string(),
            site_id,
            file_id,
            mime: mime.to_string(),
            size_bytes: fetched.bytes.len() as u64,
            sha256,
            from_cache: false,
            read_state: "downloaded".into(),
            principal_key: principal.key,
            data: fetched.bytes,
        })
    }

    /// 站点删除/改址/停用时清理该站点的缓存元数据与文件。
    pub fn invalidate_remote_file_cache_for_site(&self, site_id: &str) -> ServiceResult<()> {
        let (space_id, _) = self.space_identity();
        let records = self.with_db(|db| db.list_remote_file_cache_for_site(site_id))?;
        let dir = cache_dir(&self.remote_file_cache_root(), &space_id, site_id);
        for record in &records {
            let _ = std::fs::remove_file(dir.join(&record.cache_key));
        }
        let _ = std::fs::remove_dir(&dir);
        self.with_db(|db| db.delete_remote_file_cache_for_site(site_id))?;
        Ok(())
    }

    /// 清理当前数据空间的过期/超限缓存（只删缓存，不影响任务数据）。
    ///
    /// 在同一把数据空间锁内读取记录、删除文件并扫描孤儿文件，避免与在途
    /// 缓存写入互相踩踏。目录扫描只处理本空间下的一级站点目录、只删除普通文件
    /// （跳过符号链接）且只匹配应用自己的缓存文件名。
    pub fn cleanup_remote_file_cache(&self) -> ServiceResult<()> {
        let guard = self.state.lock().unwrap();
        let space_id = guard.space_id.clone();
        let root = self.remote_file_cache_root();
        let records = guard.db.list_remote_file_cache()?;
        let mut referenced: HashSet<PathBuf> = HashSet::new();
        for record in &records {
            referenced.insert(cache_dir(&root, &space_id, &record.site_id).join(&record.cache_key));
        }
        let mut total: u64 = 0;
        let mut kept = 0usize;
        let mut to_delete: Vec<RemoteFileCacheRecord> = Vec::new();

        // records 已按 fetched_at 升序：先淘汰过期与超限的最旧项。
        for record in records {
            let expired = is_record_expired(&record);
            let over = total.saturating_add(record.size_bytes) > MAX_CACHE_BYTES
                || kept >= MAX_CACHE_FILES;
            if expired || over {
                to_delete.push(record);
            } else {
                total = total.saturating_add(record.size_bytes);
                kept += 1;
            }
        }
        for record in &to_delete {
            let path = cache_dir(&root, &space_id, &record.site_id).join(&record.cache_key);
            referenced.remove(&path);
            let _ = std::fs::remove_file(&path);
            let _ = guard
                .db
                .delete_remote_file_cache(&record.site_id, &record.file_id);
        }
        scan_orphans(&root, &space_id, &referenced);
        Ok(())
    }

    fn cleanup_remote_file_cache_best_effort(&self) {
        let _ = self.cleanup_remote_file_cache();
    }

    fn ensure_identity(&self, space_id: &str, generation: u64) -> ServiceResult<()> {
        let (current_space, current_generation) = self.space_identity();
        if current_space != space_id || current_generation != generation {
            return Err(ServiceError::data_space_changed(
                "数据空间已切换，本次远端图片读取结果不会写入新库",
            ));
        }
        Ok(())
    }

    fn ensure_identity_and_revision(
        &self,
        space_id: &str,
        generation: u64,
        site_revision: u64,
    ) -> ServiceResult<()> {
        self.ensure_identity(space_id, generation)?;
        if self.site_revision() != site_revision {
            return Err(site_changed_error());
        }
        Ok(())
    }

    /// 元数据业务失败时使相关缓存失效；若这期间切库/站点变化，返回变化错误。
    fn invalidate_cache_for_request(
        &self,
        site_id: &str,
        file_id: &str,
        space_id: &str,
        generation: u64,
        site_revision: u64,
    ) -> ServiceResult<()> {
        self.ensure_identity_and_revision(space_id, generation, site_revision)?;
        self.invalidate_cache_entry_in_space(site_id, file_id, space_id)
    }

    fn invalidate_cache_entry_in_space(
        &self,
        site_id: &str,
        file_id: &str,
        space_id: &str,
    ) -> ServiceResult<()> {
        let record = self.with_db(|db| db.get_remote_file_cache(site_id, file_id))?;
        if let Some(record) = record {
            let path = cache_dir(&self.remote_file_cache_root(), space_id, site_id)
                .join(&record.cache_key);
            let _ = std::fs::remove_file(path);
            self.with_db(|db| db.delete_remote_file_cache(site_id, file_id))?;
        }
        Ok(())
    }

    /// 复核 generation、站点版本与站点关键字段；不满足即拒绝交付。
    fn verify_site_and_identity(
        &self,
        site_id: &str,
        expected: &SiteConfig,
        space_id: &str,
        generation: u64,
        site_revision: u64,
    ) -> ServiceResult<()> {
        let guard = self.state.lock().unwrap();
        if guard.space_id != space_id || guard.generation != generation {
            return Err(ServiceError::data_space_changed(
                "数据空间已切换，本次远端图片读取已取消",
            ));
        }
        if self.site_revision() != site_revision {
            return Err(site_changed_error());
        }
        check_site_locked(&guard.db, site_id, expected)
    }

    /// 在锁内复核站点/空间并读取缓存；任何不一致都返回 None 走重新下载。
    fn read_cached_checked(
        &self,
        record: &RemoteFileCacheRecord,
        expected: &SiteConfig,
        space_id: &str,
        generation: u64,
        site_revision: u64,
        limit: u64,
    ) -> ServiceResult<Option<Vec<u8>>> {
        let guard = self.state.lock().unwrap();
        if guard.space_id != space_id || guard.generation != generation {
            return Err(ServiceError::data_space_changed(
                "数据空间已切换，本次远端图片读取已取消",
            ));
        }
        if self.site_revision() != site_revision {
            return Err(site_changed_error());
        }
        check_site_locked(&guard.db, &record.site_id, expected)?;
        let path = cache_dir(&self.remote_file_cache_root(), space_id, &record.site_id)
            .join(&record.cache_key);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(_) => return Ok(None),
        };
        if bytes.len() as u64 > limit || bytes.len() as u64 != record.size_bytes {
            return Ok(None);
        }
        if sha256_hex(&bytes) != record.sha256 {
            return Ok(None);
        }
        match classify_image(&bytes) {
            Some((mime, _)) if mime == record.mime => Ok(Some(bytes)),
            _ => Ok(None),
        }
    }

    /// 在锁内复核 generation/site revision/站点指纹后写文件并 upsert 记录。
    /// 返回 false 表示本地存储失败（本次仍可交付），站点/空间变化则返回错误。
    #[allow(clippy::too_many_arguments)]
    fn persist_cache_checked(
        &self,
        site_id: &str,
        expected: &SiteConfig,
        space_id: &str,
        generation: u64,
        site_revision: u64,
        record: &RemoteFileCacheRecord,
        bytes: &[u8],
        previous: Option<&RemoteFileCacheRecord>,
    ) -> ServiceResult<bool> {
        let guard = self.state.lock().unwrap();
        if guard.space_id != space_id || guard.generation != generation {
            return Err(ServiceError::data_space_changed(
                "数据空间已切换，本次远端图片读取结果不会写入新库",
            ));
        }
        if self.site_revision() != site_revision {
            return Err(site_changed_error());
        }
        check_site_locked(&guard.db, site_id, expected)?;

        let dir = cache_dir(&self.remote_file_cache_root(), space_id, site_id);
        if std::fs::create_dir_all(&dir).is_err() {
            return Ok(false);
        }
        let final_path = dir.join(&record.cache_key);
        let temp_path = dir.join(format!(
            ".{}.part-{}",
            record.cache_key,
            uuid::Uuid::new_v4()
        ));
        if write_atomic(&temp_path, &final_path, bytes).is_err() {
            let _ = std::fs::remove_file(&temp_path);
            return Ok(false);
        }
        if guard.db.upsert_remote_file_cache(record).is_err() {
            let _ = std::fs::remove_file(&final_path);
            return Ok(false);
        }
        if let Some(previous) = previous {
            if previous.cache_key != record.cache_key {
                let _ = std::fs::remove_file(dir.join(&previous.cache_key));
            }
        }
        Ok(true)
    }
}

fn metadata_error_invalidates_cache(code: &str) -> bool {
    matches!(
        code,
        "AUTH_REQUIRED" | "FORBIDDEN" | "NOT_FOUND" | "UNSUPPORTED_MEDIA_TYPE" | "VALIDATION_ERROR"
    )
}

/// 元数据 200 必须能证明附件属于当前远端任务；无法证明就拒绝，不猜测。
fn validate_attachment_relation(
    metadata: &RemoteFileMetadata,
    remote_id: &str,
    requested_file_id: &str,
) -> ServiceResult<()> {
    if !metadata.file_id.is_empty() && metadata.file_id.trim() != requested_file_id {
        return Err(ServiceError::not_found("远端返回的文件 ID 与请求不一致"));
    }
    let object_type = metadata
        .object_type
        .as_deref()
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if object_type != "task" {
        return Err(ServiceError::forbidden(
            "无法证明该附件属于当前任务（远端 objectType 不是 task）",
        ));
    }
    let object_id = metadata.object_id.as_deref().map(str::trim).unwrap_or("");
    if object_id.is_empty() {
        return Err(ServiceError::forbidden(
            "远端文件元数据缺少 objectID，无法证明任务归属",
        ));
    }
    if object_id != remote_id.trim() {
        return Err(ServiceError::not_found(format!(
            "该附件属于远端任务 {}，不是当前任务 {}",
            object_id,
            remote_id.trim()
        )));
    }
    Ok(())
}

fn site_changed_error() -> ServiceError {
    ServiceError::new(
        "SITE_CHANGED",
        "站点配置已停用/删除/改址或换账号，本次远端图片读取已取消",
    )
    .retryable(true)
    .next("retry")
}

fn check_site_locked(db: &Database, site_id: &str, expected: &SiteConfig) -> ServiceResult<()> {
    let current = match db.get_site(site_id) {
        Ok(site) => site,
        Err(TodoError::NotFound(_)) => return Err(site_changed_error()),
        Err(err) => return Err(err.into()),
    };
    if !current.enabled
        || current.base_url.trim() != expected.base_url.trim()
        || current.account != expected.account
        || current.profile_ref != expected.profile_ref
    {
        return Err(site_changed_error());
    }
    Ok(())
}

/// 清理当前空间下无记录引用的缓存文件；只处理普通文件与严格文件名，跳过符号链接。
fn scan_orphans(root: &Path, space_id: &str, referenced: &HashSet<PathBuf>) {
    let space_dir = root.join(safe_component(space_id));
    let Ok(site_entries) = std::fs::read_dir(&space_dir) else {
        return;
    };
    for site_entry in site_entries.flatten() {
        let site_path = site_entry.path();
        let Ok(site_meta) = std::fs::symlink_metadata(&site_path) else {
            continue;
        };
        if !site_meta.is_dir() || site_meta.file_type().is_symlink() {
            continue;
        }
        let Ok(file_entries) = std::fs::read_dir(&site_path) else {
            continue;
        };
        for file_entry in file_entries.flatten() {
            let path = file_entry.path();
            let Ok(file_meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !file_meta.is_file() || file_meta.file_type().is_symlink() {
                continue;
            }
            let name = file_entry.file_name();
            let name = name.to_string_lossy();
            if is_cache_file_name(&name) && !referenced.contains(&path) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

fn is_cache_file_name(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if !matches!(ext, "png" | "jpg" | "gif" | "webp" | "bmp") {
        return false;
    }
    let Some((id, hash)) = stem.split_once('-') else {
        return false;
    };
    !id.is_empty()
        && id.chars().all(|c| c.is_ascii_digit())
        && hash.len() == 16
        && hash.chars().all(|c| c.is_ascii_hexdigit())
}

/// 校验响应状态、Content-Type、大小与文件魔数；返回 `(mime, ext)`。
///
/// 不信任扩展名与远端 Content-Type：以文件魔数为准，并要求声明的图片类型与
/// 魔数一致；HTML/SVG/文本/JSON 一律拒绝，避免把可执行内容当位图缓存。
pub fn validate_response(
    status: u16,
    content_type: Option<&str>,
    bytes: &[u8],
    limit: u64,
) -> ServiceResult<(&'static str, &'static str)> {
    if !(200..300).contains(&status) {
        return Err(map_status_error(status));
    }
    if bytes.is_empty() {
        return Err(ServiceError::new("REMOTE_UNAVAILABLE", "远端返回空响应").retryable(true));
    }
    if bytes.len() as u64 > limit {
        return Err(ServiceError::new(
            "TOO_LARGE",
            format!("远端图片超过本次上限 {} 字节", limit),
        ));
    }
    if let Some(ct) = content_type {
        let ct = ct.to_ascii_lowercase();
        if ct.contains("svg")
            || ct.contains("html")
            || ct.contains("json")
            || ct.starts_with("text/")
        {
            return Err(ServiceError::new(
                "UNSUPPORTED_MEDIA_TYPE",
                "远端返回的是登录页/文本/可执行内容，不是位图",
            ));
        }
    }
    let (mime, ext) = classify_image(bytes).ok_or_else(|| {
        ServiceError::new(
            "UNSUPPORTED_MEDIA_TYPE",
            "响应内容不是受支持的位图（png/jpeg/gif/webp/bmp）",
        )
    })?;
    if let Some(ct) = content_type {
        let declared = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if declared.starts_with("image/") && declared != "image/*" && declared != mime {
            return Err(ServiceError::new(
                "UNSUPPORTED_MEDIA_TYPE",
                format!("声明的 Content-Type（{declared}）与文件魔数（{mime}）不一致"),
            ));
        }
    }
    Ok((mime, ext))
}

/// 按文件魔数识别受支持的位图（不使用扩展名）。
pub fn classify_image(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(("image/png", "png"));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("image/jpeg", "jpg"));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("image/gif", "gif"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", "webp"));
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 14 {
        return Some(("image/bmp", "bmp"));
    }
    None
}

fn map_status_error(status: u16) -> ServiceError {
    match status {
        401 | 407 => {
            ServiceError::new("AUTH_REQUIRED", "禅道登录态无效或已过期").next("login_zentao_cli")
        }
        403 => ServiceError::new("FORBIDDEN", "当前账号无权读取该附件"),
        404 => ServiceError::new("NOT_FOUND", "远端附件不存在（可能已被删除）"),
        429 => ServiceError::new("REMOTE_UNAVAILABLE", "远端限流，请稍后重试").retryable(true),
        _ => ServiceError::new(
            "REMOTE_UNAVAILABLE",
            format!("远端附件接口返回 HTTP {status}"),
        )
        .retryable(true),
    }
}

fn map_adapter_error(err: AdapterError) -> ServiceError {
    let next = |code: &str| -> Option<&'static str> {
        match code {
            "AUTH_REQUIRED" => Some("login_zentao_cli"),
            "REMOTE_FILE_UNSUPPORTED" | "CLI_NOT_FOUND" => Some("install_zentao_cli"),
            _ => None,
        }
    };
    let code = match err.code.as_str() {
        "AUTH_REQUIRED" => "AUTH_REQUIRED",
        // 适配器/SDK 不支持下载时，用户应检查 zentao-cli 安装，而不是重复登录。
        "REMOTE_FILE_UNSUPPORTED" => "REMOTE_UNAVAILABLE",
        "FORBIDDEN" => "FORBIDDEN",
        "NOT_FOUND" => "NOT_FOUND",
        "TOO_LARGE" => "TOO_LARGE",
        "UNSUPPORTED_MEDIA_TYPE" => "UNSUPPORTED_MEDIA_TYPE",
        "VALIDATION_ERROR" => "VALIDATION_ERROR",
        other => {
            let _ = other;
            "REMOTE_UNAVAILABLE"
        }
    };
    let mut out = ServiceError::new(code, err.message).retryable(err.retryable);
    if let Some(action) = next(&err.code) {
        out = out.next(action);
    }
    out
}

fn is_record_expired(record: &RemoteFileCacheRecord) -> bool {
    match record.expires_at.as_deref() {
        Some(value) => parse_time(value).map(|at| at <= Utc::now()).unwrap_or(true),
        None => false,
    }
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn cache_dir(root: &Path, space_id: &str, site_id: &str) -> PathBuf {
    root.join(safe_component(space_id))
        .join(safe_component(site_id))
}

fn safe_component(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "_".into()
    } else {
        cleaned
    }
}

fn write_atomic(temp: &Path, target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(temp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(temp, target)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

/// 标准 base64（带 padding），避免为单次按需读图引入额外依赖。
pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
    ];

    #[test]
    fn classifies_by_magic_not_extension() {
        assert_eq!(classify_image(PNG), Some(("image/png", "png")));
        assert_eq!(
            classify_image(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(("image/jpeg", "jpg"))
        );
        assert_eq!(classify_image(b"GIF89a...."), Some(("image/gif", "gif")));
        assert!(classify_image(b"<html><body>login</body></html>").is_none());
        assert!(classify_image(b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>").is_none());
    }

    #[test]
    fn rejects_html_svg_json_and_mime_mismatch() {
        let err = validate_response(200, Some("text/html"), PNG, 1024).unwrap_err();
        assert_eq!(err.code, "UNSUPPORTED_MEDIA_TYPE");
        let err = validate_response(200, Some("image/svg+xml"), b"<svg/>", 1024).unwrap_err();
        assert_eq!(err.code, "UNSUPPORTED_MEDIA_TYPE");
        let err = validate_response(200, Some("application/json"), PNG, 1024).unwrap_err();
        assert_eq!(err.code, "UNSUPPORTED_MEDIA_TYPE");
        let err = validate_response(200, Some("image/jpeg"), PNG, 1024).unwrap_err();
        assert_eq!(err.code, "UNSUPPORTED_MEDIA_TYPE");
        // 通用二进制类型交给魔数判定。
        assert_eq!(
            validate_response(200, Some("application/octet-stream"), PNG, 1024).unwrap(),
            ("image/png", "png")
        );
        // 无 Content-Type 也可由魔数判定。
        assert_eq!(
            validate_response(200, None, PNG, 1024).unwrap(),
            ("image/png", "png")
        );
    }

    #[test]
    fn enforces_size_and_status() {
        let err = validate_response(200, Some("image/png"), PNG, 4).unwrap_err();
        assert_eq!(err.code, "TOO_LARGE");
        assert_eq!(
            validate_response(401, None, PNG, 1024).unwrap_err().code,
            "AUTH_REQUIRED"
        );
        assert_eq!(
            validate_response(403, None, PNG, 1024).unwrap_err().code,
            "FORBIDDEN"
        );
        assert_eq!(
            validate_response(404, None, PNG, 1024).unwrap_err().code,
            "NOT_FOUND"
        );
        assert_eq!(
            validate_response(500, None, PNG, 1024).unwrap_err().code,
            "REMOTE_UNAVAILABLE"
        );
    }

    #[test]
    fn base64_round_trips_known_vector() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn origin_and_cache_paths_are_stable_and_opaque() {
        assert_eq!(
            content::site_origin("http://192.168.8.253:18888/zentao"),
            Some("http://192.168.8.253:18888".into())
        );
        assert_eq!(
            content::site_origin("https://zentao.example.com"),
            Some("https://zentao.example.com:443".into())
        );
        assert_eq!(content::site_origin("ftp://x"), None);
        assert_eq!(content::site_origin("http://user@host"), None);
        assert_eq!(content::site_origin("http://host?x=1"), None);
        assert_eq!(content::site_origin("http://host#frag"), None);
        assert_eq!(content::site_origin("http://ho st"), None);
        let dir = cache_dir(Path::new("C:/cache"), "space-1", "site-2");
        assert!(dir.ends_with(Path::new("space-1").join("site-2")));
        assert_eq!(safe_component("..\\evil/"), "___evil_");
    }
}
