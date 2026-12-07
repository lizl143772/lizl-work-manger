//! 禅道站内图片的受控按需读取与缓存。
//!
//! 边界（见 item114 任务书）：
//! - 唯一入口是 `fetch_task_attachment(task_id, attachment_id)`：只接受某个任务
//!   正文/附件清单里真实存在的站内图片，绝不接受任意 URL 或裸 fileID；
//! - 只向已配置且启用的站点发起固定 API 路径请求，适配器负责不跟随重定向、
//!   不把凭据发往其他 origin；本层再做内容类型、文件魔数、大小与状态校验；
//! - 缓存按数据空间与站点隔离，文件名不透明、原子写入，失败不留半文件；
//! - 网络调用绝不持有数据库锁；提交缓存前复核 generation，切库后在途结果不写新库。

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::integrations::AdapterError;
use crate::models::integration::RemoteFileCacheRecord;
use crate::services::content;
use crate::services::{ServiceError, ServiceResult, WorkManagerService};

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

        // 2) 站点必须存在且启用；origin 与缓存记录必须严格一致。
        let site = self.with_db(|db| db.get_site(&site_id))?;
        if !site.enabled {
            return Err(ServiceError::forbidden("站点已停用，不能读取远端图片").next("enable_site"));
        }
        let origin = content::site_origin(&site.base_url)
            .ok_or_else(|| ServiceError::validation("站点 base_url 非法（只支持 http/https）"))?;

        // 3) 命中缓存：重新校验可见性、origin、有效期、大小与指纹。
        let previous_record = self.with_db(|db| db.get_remote_file_cache(&site_id, &file_id))?;
        if let Some(record) = &previous_record {
            if record.site_origin == origin && !is_record_expired(&record) {
                let path = cache_dir(&self.remote_file_cache_root(), &space_before, &site_id)
                    .join(&record.cache_key);
                if let Ok(bytes) = std::fs::read(&path) {
                    if bytes.len() as u64 <= limit
                        && bytes.len() as u64 == record.size_bytes
                        && sha256_hex(&bytes) == record.sha256
                        && classify_image(&bytes).is_some()
                    {
                        self.ensure_identity(&space_before, generation_before)?;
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
                            data: bytes,
                        });
                    }
                }
            }
        }

        // 4) 网络读取：不持有数据库锁；同一进程内串行，限制并发峰值。
        let _fetch_guard = self
            .remote_file_fetch_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let fetched = self
            .adapter()
            .fetch_file(
                &site,
                &file_id,
                limit,
                Duration::from_millis(FETCH_TIMEOUT_MS),
            )
            .map_err(map_adapter_error)?;

        let (mime, ext) = validate_response(
            fetched.status,
            fetched.content_type.as_deref(),
            &fetched.bytes,
            limit,
        )?;
        let sha256 = sha256_hex(&fetched.bytes);

        // 5) 写缓存前复核数据空间与 generation：切库后在途结果不写新库。
        self.ensure_identity(&space_before, generation_before)?;

        let cache_key = format!("{}-{}.{}", file_id, &sha256[..16.min(sha256.len())], ext);
        let dir = cache_dir(&self.remote_file_cache_root(), &space_before, &site_id);
        std::fs::create_dir_all(&dir).map_err(storage_error)?;
        let final_path = dir.join(&cache_key);
        let temp_path = dir.join(format!(".{}.part-{}", cache_key, uuid::Uuid::new_v4()));
        if let Err(e) = write_atomic(&temp_path, &final_path, &fetched.bytes) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(storage_error(e));
        }

        let now = Utc::now();
        let record = RemoteFileCacheRecord {
            site_id: site_id.clone(),
            file_id: file_id.clone(),
            local_task_id: Some(task_id.to_string()),
            object_type: None,
            object_id: None,
            mime: mime.to_string(),
            size_bytes: fetched.bytes.len() as u64,
            sha256: sha256.clone(),
            cache_key: cache_key.clone(),
            source: "zentao".into(),
            read_state: "cached".into(),
            site_origin: origin,
            fetched_at: now.to_rfc3339(),
            expires_at: Some((now + chrono::Duration::seconds(CACHE_TTL_SECS)).to_rfc3339()),
            last_verified_at: Some(now.to_rfc3339()),
        };
        self.with_db(|db| db.upsert_remote_file_cache(&record))?;
        // 内容变化时清理被替换的旧文件，避免缓存目录留下无人引用的孤儿文件。
        if let Some(previous) = previous_record {
            if previous.cache_key != cache_key {
                let old = cache_dir(&self.remote_file_cache_root(), &space_before, &site_id)
                    .join(&previous.cache_key);
                let _ = std::fs::remove_file(old);
            }
        }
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
    pub fn cleanup_remote_file_cache(&self) -> ServiceResult<()> {
        let (space_id, _) = self.space_identity();
        let root = self.remote_file_cache_root();
        let records = self.with_db(|db| db.list_remote_file_cache())?;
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
        for record in to_delete {
            let dir = cache_dir(&root, &space_id, &record.site_id);
            let _ = std::fs::remove_file(dir.join(&record.cache_key));
            let _ =
                self.with_db(|db| db.delete_remote_file_cache(&record.site_id, &record.file_id));
        }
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

fn storage_error(err: impl std::fmt::Display) -> ServiceError {
    ServiceError::new("STORAGE_ERROR", format!("缓存写入失败：{err}"))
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
        let dir = cache_dir(Path::new("C:/cache"), "space-1", "site-2");
        assert!(dir.ends_with(Path::new("space-1").join("site-2")));
        assert_eq!(safe_component("..\\evil/"), "___evil_");
    }
}
