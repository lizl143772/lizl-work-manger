//! 统一内容模型：正文格式声明、指纹、HTML→Markdown 归一化与禅道图片解析。
//!
//! 设计原则（见 item110 规划与 item112 任务书）：
//! - `description` 是唯一的「当前编辑基准」，派生视图按需计算，绝不回写；
//! - HTML 解析必须用真正的 DOM 解析器（html5ever/dom_query），不用正则硬拼；
//! - 站内图片统一改写为带站点作用域的占位语法 `zentao-file://<site_id>/<file_id>.<ext>`，
//!   永远不是网络 URL；解析不出的站内图片保留明确占位，绝不静默删图；
//! - `content_hash` 是 `(content_format, description)` 的 SHA-256 指纹；
//! - AI（MCP）、页面（Tauri）与发布共用这一份转换实现。

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 转换器版本。派生结果如需缓存，必须以 `(content_hash, CONVERTER_VERSION)` 校验失效。
pub const CONVERTER_VERSION: u32 = 1;

/// 正文格式枚举语义。数据库列存字符串，读取时归一。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentFormat {
    Html,
    Markdown,
    Plain,
    Unknown,
}

impl ContentFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            ContentFormat::Html => "html",
            ContentFormat::Markdown => "markdown",
            ContentFormat::Plain => "plain",
            ContentFormat::Unknown => "unknown",
        }
    }

    /// 无法识别/为空时归一为 `unknown`，绝不擅自当成 html。
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("html") => ContentFormat::Html,
            Some("markdown") | Some("md") => ContentFormat::Markdown,
            Some("plain") | Some("text") => ContentFormat::Plain,
            _ => ContentFormat::Unknown,
        }
    }
}

/// 计算 `(content_format, description)` 的 SHA-256 指纹。
///
/// 用 `\u{0}` 分隔两个字段，避免 (`ab`,`c`) 与 (`a`,`bc`) 撞成同一串；
/// `None` 与空串刻意区分（前者是「远端没有正文」，后者是「显式空正文」）。
pub fn compute_content_hash(format: &str, description: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(format.as_bytes());
    hasher.update([0u8]);
    match description {
        Some(text) => {
            hasher.update([1u8]);
            hasher.update(text.as_bytes());
        }
        None => hasher.update([0u8]),
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{:02x}", byte));
    }
    out
}

/// 粗略判断一段文本是否带明确 HTML 结构。用于 `unknown` 的兜底：
/// 含结构就按 HTML 清洗转换，否则按纯文本保留，绝不静默丢内容。
pub fn looks_like_html(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    const TAGS: &[&str] = &[
        "<p",
        "<div",
        "<br",
        "<span",
        "<img",
        "<table",
        "<ul",
        "<ol",
        "<li",
        "<h1",
        "<h2",
        "<h3",
        "<h4",
        "<h5",
        "<h6",
        "<pre",
        "<code",
        "<blockquote",
        "<strong",
        "<em",
        "<a ",
        "<hr",
    ];
    TAGS.iter().any(|tag| lower.contains(tag))
}

// ---------- 结构化图片引用 ----------

/// 一条正文/附件图片引用。页面、MCP 与发布共用同一结构。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachmentMeta {
    /// 任务内稳定标识：`att-zentao-<file_id>` / `att-local-<index>` / `att-external-<n>`。
    pub id: String,
    /// MCP 资源 URI：`wm://tasks/<task_id>/attachments/<id>`。
    pub uri: String,
    /// `zentao` | `local` | `external`
    pub source: String,
    /// inline（正文内联）/ attachment（远端附件清单）/ external（外站图片）
    pub placement: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ext: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// inline_base64（本地粘贴图）/ downloadable（禅道站内图，可按需读取）/
    /// cached（已缓存）/ external_url / unverified / auth_required（读取时缺登录态）
    pub read_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    /// 本地附件在 `tasks.attachments` JSON 数组中的下标（仅 source=local）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_index: Option<usize>,
    /// 是否可通过应用自身受控通道按需读取（仅 source=zentao）。
    #[serde(default)]
    pub can_fetch: bool,
    /// none / cached / stale（仅 source=zentao）。
    #[serde(default)]
    pub cache_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_expires_at: Option<String>,
}

impl AttachmentMeta {
    pub fn with_uri(mut self, task_id: &str) -> Self {
        self.uri = format!("wm://tasks/{}/attachments/{}", task_id, self.id);
        self
    }
}

/// 派生内容视图（按需计算，不落库）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContentView {
    pub task_id: String,
    /// 当前的编辑基准格式（html/markdown/plain/unknown）。
    pub content_format: String,
    /// 归一化后的干净 Markdown（AI/页面共用）。
    pub normalized_markdown: String,
    /// 否由 HTML 派生（前端据此决定编辑器首次加载的基准）。
    pub derived_from_html: bool,
    /// 是否存在远端保真原文。
    pub raw_available: bool,
    /// 本地正文是否已偏离上次同步落地的远端正文。
    pub local_edited: bool,
    /// 远端正文变化且本地已编辑（不静默覆盖）。
    pub remote_desc_conflict: bool,
    /// 合并后的图片/附件元数据（绝不包含 base64 正文）。
    pub attachments: Vec<AttachmentMeta>,
    /// 仅在显式请求时返回（`include_raw`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_remote_html: Option<String>,
}

/// 从存储层读出、供内容服务派生的原始输入。
#[derive(Clone, Debug, Default)]
pub struct ContentSource {
    pub task_id: String,
    pub description: Option<String>,
    pub content_format: Option<String>,
    pub raw_remote_html: Option<String>,
    pub content_hash: Option<String>,
    pub last_synced_desc_hash: Option<String>,
    pub remote_desc_conflict: bool,
    pub attachments_json: Option<String>,
    pub site_id: Option<String>,
    pub site_base_url: Option<String>,
    /// 与 `site_id` 同一条 remote_link 的远端任务 ID（用于附件归属校验）。
    pub remote_id: Option<String>,
    /// 从远端快照 `files` / `storyFiles` 解析出的附件元数据。
    pub remote_files: Vec<RemoteFileMeta>,
    /// 本站点已缓存的远端附件元数据（用于标注 cached/downloadable）。
    pub cached_files: Vec<crate::models::integration::RemoteFileCacheRecord>,
}

#[derive(Clone, Debug, Default)]
pub struct RemoteFileMeta {
    pub file_id: Option<String>,
    pub filename: Option<String>,
    pub ext: Option<String>,
    pub mime: Option<String>,
    pub size_bytes: Option<u64>,
}

/// 派生完整内容视图。`include_raw=false` 时不返回 raw 文本（仍会给出 raw_available）。
pub fn derive_view(src: &ContentSource, include_raw: bool) -> ContentView {
    let format = ContentFormat::parse(src.content_format.as_deref());
    let description = src.description.as_deref();
    let site_id = src.site_id.as_deref();
    let base_url = src.site_base_url.as_deref();

    let (normalized_markdown, mut attachments) = match format {
        ContentFormat::Html => html_to_markdown(description.unwrap_or(""), site_id, base_url),
        ContentFormat::Markdown | ContentFormat::Plain => (
            description.unwrap_or("").to_string(),
            extract_from_text(description.unwrap_or(""), site_id, base_url),
        ),
        ContentFormat::Unknown => {
            if let Some(text) = description {
                if looks_like_html(text) {
                    html_to_markdown(text, site_id, base_url)
                } else {
                    (text.to_string(), Vec::new())
                }
            } else {
                (String::new(), Vec::new())
            }
        }
    };

    // 远端附件清单（files/storyFiles）去重合并，不覆盖正文内联引用。
    for file in &src.remote_files {
        let file_id = match file.file_id.as_deref().filter(|v| !v.trim().is_empty()) {
            Some(v) => v.to_string(),
            None => continue,
        };
        let id = format!("att-zentao-{}", file_id);
        if attachments.iter().any(|a| a.id == id) {
            // 清单里有更完整的文件名/大小，补齐内联引用缺失的元数据。
            if let Some(existing) = attachments.iter_mut().find(|a| a.id == id) {
                let generic_name = existing
                    .filename
                    .as_deref()
                    .map(|name| name.starts_with(&format!("{}.", file_id)))
                    .unwrap_or(true);
                if generic_name {
                    if let Some(name) = file.filename.clone() {
                        existing.filename = Some(name);
                    }
                }
                if existing.size_bytes.is_none() {
                    existing.size_bytes = file.size_bytes;
                }
                if existing.ext.is_none() {
                    existing.ext = file.ext.clone();
                }
            }
            continue;
        }
        let ext = file
            .ext
            .clone()
            .or_else(|| file.filename.as_deref().and_then(ext_from_filename));
        let remote_path = zentao_remote_path(&file_id, ext.as_deref());
        attachments.push(AttachmentMeta {
            id,
            uri: String::new(),
            source: "zentao".into(),
            placement: "attachment".into(),
            site_id: site_id.map(|s| s.to_string()),
            file_id: Some(file_id),
            ext: ext.clone(),
            filename: file.filename.clone(),
            mime: file.mime.clone().or_else(|| mime_from_ext(ext.as_deref())),
            size_bytes: file.size_bytes,
            read_state: "downloadable".into(),
            remote_path: Some(remote_path.clone()),
            remote_url: base_url.map(|b| join_url(b, &remote_path)),
            local_index: None,
            can_fetch: true,
            cache_state: "none".into(),
            cached_size_bytes: None,
            cached_sha256: None,
            cache_expires_at: None,
        });
    }

    // 本地粘贴图片：只给元数据，绝不内联 base64。
    if let Some(raw) = src.attachments_json.as_deref() {
        for (index, meta) in parse_local_attachments(raw).into_iter().enumerate() {
            attachments.push(AttachmentMeta {
                id: format!("att-local-{}", index),
                uri: String::new(),
                source: "local".into(),
                placement: "attachment".into(),
                site_id: None,
                file_id: None,
                ext: None,
                filename: None,
                mime: meta.mime,
                size_bytes: meta.size_bytes,
                read_state: "inline_base64".into(),
                remote_path: None,
                remote_url: None,
                local_index: Some(index),
                can_fetch: false,
                cache_state: "none".into(),
                cached_size_bytes: None,
                cached_sha256: None,
                cache_expires_at: None,
            });
        }
    }

    // 标注站内图片的缓存状态：命中且未过期 = cached；origin 变化/过期 = stale。
    let current_origin = base_url.and_then(site_origin);
    let now = chrono::Utc::now();
    for attachment in attachments.iter_mut() {
        attachment.uri = format!("wm://tasks/{}/attachments/{}", src.task_id, attachment.id);
        if attachment.source != "zentao" {
            continue;
        }
        let Some(file_id) = attachment.file_id.as_deref() else {
            continue;
        };
        if let Some(record) = src
            .cached_files
            .iter()
            .find(|record| record.file_id == file_id)
        {
            let origin_ok = match (&current_origin, record.site_origin.is_empty()) {
                (Some(current), false) => *current == record.site_origin,
                _ => false,
            };
            let not_expired = record
                .expires_at
                .as_deref()
                .map(|value| !is_expired(value, now))
                .unwrap_or(true);
            // v16 起缓存必须绑定实际登录主体；v15 旧记录（NULL）按 stale 处理，
            // 真正交付前仍会回源校验并重新绑定。
            let principal_bound = record
                .principal_key
                .as_deref()
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false);
            if origin_ok && not_expired && principal_bound {
                attachment.read_state = "cached".into();
                attachment.cache_state = "cached".into();
                attachment.cached_size_bytes = Some(record.size_bytes);
                attachment.cached_sha256 = Some(record.sha256.clone());
                attachment.cache_expires_at = record.expires_at.clone();
                if attachment.size_bytes.is_none() {
                    attachment.size_bytes = Some(record.size_bytes);
                }
                if attachment.mime.is_none() {
                    attachment.mime = Some(record.mime.clone());
                }
            } else {
                attachment.cache_state = "stale".into();
            }
        }
    }

    let local_edited = match (
        src.content_hash.as_deref(),
        src.last_synced_desc_hash.as_deref(),
    ) {
        (Some(current), Some(synced)) => current != synced,
        // 从未同步过的本地任务没有 last_synced，不算“编辑过远端正文”。
        (_, None) => false,
        (None, Some(_)) => true,
    };

    ContentView {
        task_id: src.task_id.clone(),
        content_format: format.as_str().to_string(),
        normalized_markdown,
        derived_from_html: matches!(format, ContentFormat::Html),
        raw_available: src.raw_remote_html.is_some(),
        local_edited,
        remote_desc_conflict: src.remote_desc_conflict,
        attachments,
        raw_remote_html: if include_raw {
            src.raw_remote_html.clone()
        } else {
            None
        },
    }
}

/// 只取归一化 Markdown（列表摘要用，不做附件合并）。
pub fn normalized_markdown(
    content_format: Option<&str>,
    description: Option<&str>,
    site_id: Option<&str>,
    base_url: Option<&str>,
) -> String {
    let format = ContentFormat::parse(content_format);
    let Some(text) = description else {
        return String::new();
    };
    match format {
        ContentFormat::Html => html_to_markdown(text, site_id, base_url).0,
        ContentFormat::Markdown | ContentFormat::Plain => text.to_string(),
        ContentFormat::Unknown => {
            if looks_like_html(text) {
                html_to_markdown(text, site_id, base_url).0
            } else {
                text.to_string()
            }
        }
    }
}

// ---------- HTML → Markdown ----------

/// 解析 HTML 并转换为干净 Markdown，同时抽取结构化图片引用。
pub fn html_to_markdown(
    html: &str,
    site_id: Option<&str>,
    base_url: Option<&str>,
) -> (String, Vec<AttachmentMeta>) {
    if html.trim().is_empty() {
        return (String::new(), Vec::new());
    }
    let doc = dom_query::Document::from(html);
    let root = doc.body().or_else(|| Some(doc.root())).unwrap();
    let mut ctx = RenderCtx {
        site_id: site_id.map(|s| s.to_string()),
        base_url: base_url.map(|s| s.to_string()),
        attachments: Vec::new(),
        external_index: 0,
    };
    let raw = render_children(&root, &mut ctx, false);
    let normalized = normalize_blank_lines(&raw);
    (normalized, ctx.attachments)
}

/// 从纯 Markdown/纯文本里补充识别 `zentao-file://` 占位与外站图片。
fn extract_from_text(
    text: &str,
    _site_id: Option<&str>,
    base_url: Option<&str>,
) -> Vec<AttachmentMeta> {
    // Markdown 源已经是我们自己的占位语法时，图片元数据可由占位 URI 直接得到；
    // 这里只做最小解析，避免把正文当 HTML 再转一遍。
    let mut out = Vec::new();
    for token in text.split("](") {
        let Some(rest) = token.split(')').next() else {
            continue;
        };
        let url = rest.trim();
        if let Some(path) = url.strip_prefix("zentao-file://") {
            let mut parts = path.splitn(2, '/');
            let site = parts.next().unwrap_or("").to_string();
            let file = parts.next().unwrap_or("");
            let (file_id, ext) = split_file_name(file);
            let id = format!("att-zentao-{}", file_id);
            if out.iter().any(|a: &AttachmentMeta| a.id == id) {
                continue;
            }
            let remote_path = zentao_remote_path(&file_id, ext.as_deref());
            out.push(AttachmentMeta {
                id,
                uri: String::new(),
                source: "zentao".into(),
                placement: "inline".into(),
                site_id: Some(site),
                file_id: Some(file_id.clone()),
                ext: ext.clone(),
                filename: Some(file.to_string()),
                mime: mime_from_ext(ext.as_deref()),
                size_bytes: None,
                read_state: "downloadable".into(),
                remote_path: Some(remote_path.clone()),
                remote_url: base_url.map(|base| join_url(base, &remote_path)),
                local_index: None,
                can_fetch: true,
                cache_state: "none".into(),
                cached_size_bytes: None,
                cached_sha256: None,
                cache_expires_at: None,
            });
        }
    }
    out
}

struct RenderCtx {
    site_id: Option<String>,
    base_url: Option<String>,
    attachments: Vec<AttachmentMeta>,
    external_index: usize,
}

fn render_children(node: &dom_query::NodeRef<'_>, ctx: &mut RenderCtx, in_pre: bool) -> String {
    let children: Vec<_> = node.children_it(false).collect();
    let mut out = String::new();
    for child in children {
        out.push_str(&render_node(&child, ctx, in_pre));
    }
    out
}

fn render_node(node: &dom_query::NodeRef<'_>, ctx: &mut RenderCtx, in_pre: bool) -> String {
    if node.is_text() {
        let text = node.immediate_text().to_string();
        if in_pre {
            return text;
        }
        return escape_text(&normalize_inline_space(&text));
    }
    if !node.is_element() {
        return String::new();
    }
    let name = node
        .node_name()
        .map(|v| v.to_string().to_ascii_lowercase())
        .unwrap_or_default();
    match name.as_str() {
        "script" | "style" | "noscript" | "head" | "title" | "meta" | "link" | "iframe"
        | "object" | "embed" | "form" | "input" | "button" | "select" | "textarea" => String::new(),
        "br" => "\n".to_string(),
        "hr" => "\n\n---\n\n".to_string(),
        "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "figure"
        | "figcaption" | "dl" | "dt" | "dd" => {
            let inner = render_children(node, ctx, in_pre);
            block(inner)
        }
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = name[1..].parse::<usize>().unwrap_or(1).clamp(1, 6);
            let inner = render_children(node, ctx, in_pre);
            let text = inner.trim();
            if text.is_empty() {
                String::new()
            } else {
                format!("\n\n{} {}\n\n", "#".repeat(level), text)
            }
        }
        "strong" | "b" => wrap_inline(node, ctx, in_pre, "**"),
        "em" | "i" => wrap_inline(node, ctx, in_pre, "*"),
        "del" | "s" | "strike" => wrap_inline(node, ctx, in_pre, "~~"),
        "u" | "span" | "font" | "small" | "sup" | "sub" | "mark" | "label" => {
            render_children(node, ctx, in_pre)
        }
        "code" => {
            let text = node.text().to_string();
            if in_pre {
                text
            } else {
                format!("`{}`", text.replace('`', "\\`"))
            }
        }
        "pre" => {
            let text = node.text().to_string();
            let lang = node
                .element_children()
                .first()
                .and_then(|c| c.attr("class"))
                .map(|c| c.to_string())
                .and_then(|c| {
                    c.split_whitespace()
                        .find_map(|part| part.strip_prefix("language-").map(|s| s.to_string()))
                })
                .unwrap_or_default();
            let fence = if text.contains("```") { "````" } else { "```" };
            format!("\n\n{}{}\n{}\n{}\n\n", fence, lang, text.trim_end(), fence)
        }
        "blockquote" => {
            let inner = render_children(node, ctx, in_pre);
            let quoted = inner
                .trim()
                .lines()
                .map(|line| format!("> {}", line))
                .collect::<Vec<_>>()
                .join("\n");
            format!("\n\n{}\n\n", quoted)
        }
        "ul" => render_list(node, ctx, false),
        "ol" => render_list(node, ctx, true),
        "table" => render_table(node, ctx),
        "a" => {
            let href = node.attr("href").map(|v| v.to_string());
            let inner = render_children(node, ctx, in_pre);
            // 禅道列表接口会把站内图片外包一层 `<a href="/index.php?m=file...">`；
            // 这种链接只是图片的读取路由，不能再套成 `[![..](..)](..)` 嵌套图链。
            if href.as_deref().map(is_zentao_internal).unwrap_or(false) {
                return inner;
            }
            match href {
                Some(url) if is_safe_link(&url) && !inner.trim().is_empty() => {
                    format!("[{}]({})", inner.trim(), url.trim())
                }
                _ => inner,
            }
        }
        "img" => render_image(node, ctx),
        _ => render_children(node, ctx, in_pre),
    }
}

fn wrap_inline(
    node: &dom_query::NodeRef<'_>,
    ctx: &mut RenderCtx,
    in_pre: bool,
    marker: &str,
) -> String {
    let inner = render_children(node, ctx, in_pre);
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{}{}{}", marker, trimmed, marker)
    }
}

fn render_list(node: &dom_query::NodeRef<'_>, ctx: &mut RenderCtx, ordered: bool) -> String {
    let items: Vec<_> = node
        .element_children()
        .into_iter()
        .filter(|c| {
            c.node_name()
                .map(|n| n.to_string().eq_ignore_ascii_case("li"))
                .unwrap_or(false)
        })
        .collect();
    let mut out = String::new();
    out.push_str("\n\n");
    for (index, item) in items.iter().enumerate() {
        let marker = if ordered {
            format!("{}. ", index + 1)
        } else {
            "- ".to_string()
        };
        let inner = render_children(item, ctx, false);
        let text = inner.trim();
        if text.is_empty() {
            continue;
        }
        let mut lines = text.lines();
        if let Some(first) = lines.next() {
            out.push_str(&marker);
            out.push_str(first.trim());
            out.push('\n');
        }
        for line in lines {
            let line = line.trim_end();
            if line.is_empty() {
                continue;
            }
            out.push_str("  ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

fn render_table(node: &dom_query::NodeRef<'_>, ctx: &mut RenderCtx) -> String {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for row in collect_descendants(node, "tr") {
        let mut cells = Vec::new();
        for cell in row.element_children() {
            let name = cell
                .node_name()
                .map(|n| n.to_string().to_ascii_lowercase())
                .unwrap_or_default();
            if name == "td" || name == "th" {
                cells.push(render_children(&cell, ctx, false).trim().to_string());
            }
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return String::new();
    }
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    let mut out = String::from("\n\n");
    for (index, row) in rows.iter().enumerate() {
        let mut cells = row.clone();
        cells.resize(cols, String::new());
        out.push('|');
        for cell in &cells {
            out.push(' ');
            out.push_str(&cell.replace('|', "\\|").replace('\n', " "));
            out.push_str(" |");
        }
        out.push('\n');
        if index == 0 {
            out.push('|');
            for _ in 0..cols {
                out.push_str(" --- |");
            }
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

fn collect_descendants<'a>(
    node: &dom_query::NodeRef<'a>,
    tag: &str,
) -> Vec<dom_query::NodeRef<'a>> {
    let mut out = Vec::new();
    let mut stack: Vec<dom_query::NodeRef<'a>> = node.element_children();
    while let Some(current) = stack.pop() {
        if current
            .node_name()
            .map(|n| n.to_string().eq_ignore_ascii_case(tag))
            .unwrap_or(false)
        {
            out.push(current.clone());
        }
        stack.extend(current.element_children());
    }
    out
}

fn render_image(node: &dom_query::NodeRef<'_>, ctx: &mut RenderCtx) -> String {
    let src = node.attr("src").map(|v| v.to_string()).unwrap_or_default();
    let alt = node.attr("alt").map(|v| v.to_string()).unwrap_or_default();
    let title = node
        .attr("title")
        .map(|v| v.to_string())
        .unwrap_or_default();

    // 站内图片：从 src / alt / title 里提取 fileID 与扩展名。
    let candidate = first_non_empty(&[&src, &alt, &title]);
    if let Some((file_id, ext)) = parse_zentao_file_ref(&src, &alt, &title) {
        let ext = ext.unwrap_or_else(|| "png".to_string());
        let site = ctx.site_id.clone().unwrap_or_else(|| "site-unknown".into());
        let id = format!("att-zentao-{}", file_id);
        if !ctx.attachments.iter().any(|a| a.id == id) {
            let remote_path = zentao_remote_path(&file_id, Some(&ext));
            ctx.attachments.push(AttachmentMeta {
                id: id.clone(),
                uri: String::new(),
                source: "zentao".into(),
                placement: "inline".into(),
                site_id: Some(site.clone()),
                file_id: Some(file_id.clone()),
                ext: Some(ext.clone()),
                filename: Some(format!("{}.{}", file_id, ext)),
                mime: mime_from_ext(Some(&ext)),
                size_bytes: None,
                read_state: "downloadable".into(),
                remote_path: Some(remote_path.clone()),
                remote_url: ctx
                    .base_url
                    .as_deref()
                    .map(|base| join_url(base, &remote_path)),
                local_index: None,
                can_fetch: true,
                cache_state: "none".into(),
                cached_size_bytes: None,
                cached_sha256: None,
                cache_expires_at: None,
            });
        }
        let alt_text = if alt.trim().is_empty()
            || is_zentao_internal(&alt)
            || alt.trim().to_ascii_lowercase().starts_with("index.php")
        {
            format!("附件 #{}", file_id)
        } else {
            alt.trim().to_string()
        };
        // 块级分隔：避免图片与后文列表/文字粘连（CLI 的已知问题）。
        return format!(
            "\n\n![{}](zentao-file://{}/{}.{})\n\n",
            alt_text.replace(']', ""),
            site,
            file_id,
            ext
        );
    }

    // 站内占位但识别不出 fileID：保留明确占位，绝不静默删图。
    if is_zentao_internal(&src) || is_zentao_internal(&alt) {
        let label = candidate.unwrap_or("未知");
        return format!("\n\n[禅道图片占位: {}，暂未识别文件ID]\n\n", label);
    }

    // 外站图片：保留标准 Markdown 图片语法并标记 external。
    if src.starts_with("http://") || src.starts_with("https://") {
        ctx.external_index += 1;
        let id = format!("att-external-{}", ctx.external_index);
        ctx.attachments.push(AttachmentMeta {
            id,
            uri: String::new(),
            source: "external".into(),
            placement: "external".into(),
            site_id: None,
            file_id: None,
            ext: None,
            filename: None,
            mime: None,
            size_bytes: None,
            read_state: "external_url".into(),
            remote_path: None,
            remote_url: Some(src.clone()),
            local_index: None,
            can_fetch: false,
            cache_state: "none".into(),
            cached_size_bytes: None,
            cached_sha256: None,
            cache_expires_at: None,
        });
        let alt_text = if alt.trim().is_empty() {
            "外站图片".to_string()
        } else {
            alt.trim().to_string()
        };
        return format!("\n\n![{}]({})\n\n", alt_text.replace(']', ""), src.trim());
    }

    // 其余（data:、相对路径、历史占位）：给明确占位。
    let label = first_non_empty(&[&alt, &src, &title]).unwrap_or("未知图片");
    format!("\n\n[图片占位: {}]\n\n", label)
}

fn first_non_empty<'a>(values: &[&'a str]) -> Option<&'a str> {
    values
        .iter()
        .copied()
        .find(|v| !v.trim().is_empty())
        .map(|v| v.trim())
}

fn block(inner: String) -> String {
    if inner.trim().is_empty() {
        String::new()
    } else {
        format!("\n\n{}\n\n", inner.trim())
    }
}

/// 从 src/alt/title 中解析禅道站内图片的 fileID 与扩展名。
fn parse_zentao_file_ref(src: &str, alt: &str, title: &str) -> Option<(String, Option<String>)> {
    let texts = [src, alt, title];
    let mut file_id: Option<String> = None;
    let mut ext: Option<String> = None;

    for text in texts {
        if file_id.is_none() {
            file_id = extract_file_id(text);
        }
        if ext.is_none() {
            ext = extract_ext_param(text);
        }
    }

    // 占位形态 `{91.png}`：既给 fileID 也给扩展名。
    if file_id.is_none() {
        if let Some((id, e)) = parse_placeholder(src) {
            file_id = Some(id);
            ext = ext.or(Some(e));
        }
    }

    file_id.map(|id| (id, ext))
}

fn extract_file_id(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let key = "fileid=";
    let pos = lower.find(key)? + key.len();
    let digits: String = text[pos..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn extract_ext_param(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    // 优先匹配查询参数边界，避免把 `content=` 里的 `t=` 误当成扩展名。
    for key in ["&t=", "?t=", "&ext=", "?ext="] {
        if let Some(pos) = lower.find(key) {
            let rest = &text[pos + key.len()..];
            let value: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect();
            if !value.is_empty() && value.len() <= 8 {
                return Some(value.to_ascii_lowercase());
            }
        }
    }
    None
}

/// 解析 `{91.png}` / `{91}` 占位。
fn parse_placeholder(text: &str) -> Option<(String, String)> {
    let start = text.find('{')?;
    let rest = &text[start + 1..];
    let end = rest.find('}')?;
    let inner = &rest[..end];
    let mut parts = inner.splitn(2, '.');
    let id = parts.next()?.trim();
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let ext = parts.next().unwrap_or("png").trim().to_ascii_lowercase();
    Some((
        id.to_string(),
        if ext.is_empty() { "png".into() } else { ext },
    ))
}

fn is_zentao_internal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("m=file") && lower.contains("f=read")
}

fn zentao_remote_path(file_id: &str, ext: Option<&str>) -> String {
    let ext = ext.unwrap_or("png");
    format!("/index.php?m=file&f=read&t={}&fileID={}", ext, file_id)
}

fn join_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    if path.starts_with('/') {
        format!("{}{}", base, path)
    } else {
        format!("{}/{}", base, path)
    }
}

/// 归一化站点 origin 为 `scheme://host:port`（默认端口显式补全）。
///
/// 只接受 http/https；拒绝 userinfo（`user@host`）与空 host。它既用于绘制
/// 缓存失效边界，也用于下载前的站点校验，因此保持纯函数、可单测。
pub fn site_origin(base_url: &str) -> Option<String> {
    let trimmed = base_url.trim();
    // 与官方 normalizeSiteUrl 对齐：拒绝空白、query、hash，避免把不同站点混为一谈。
    if trimmed.chars().any(|c| c.is_whitespace()) || trimmed.contains('?') || trimmed.contains('#')
    {
        return None;
    }
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme = scheme.trim().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port, bracketed) = if let Some(stripped) = authority.strip_prefix('[') {
        let close = stripped.find(']')?;
        let host = &stripped[..close];
        let after = &stripped[close + 1..];
        let port = after.strip_prefix(':').unwrap_or("");
        (host, port, true)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
                (host, port, false)
            }
            _ => (authority, "", false),
        }
    };
    if host.is_empty() {
        return None;
    }
    let default_port = if scheme == "https" { "443" } else { "80" };
    let port = if port.is_empty() { default_port } else { port };
    let host = host.to_ascii_lowercase();
    let host = if bracketed {
        format!("[{}]", host)
    } else {
        host
    };
    Some(format!("{}://{}:{}", scheme, host, port))
}

fn is_expired(value: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
    match chrono::DateTime::parse_from_rfc3339(value) {
        Ok(at) => at.with_timezone(&chrono::Utc) <= now,
        // 无法解析的过期时间按“已过期”处理，宁可重新拉取也不无限信任旧缓存。
        Err(_) => true,
    }
}

fn split_file_name(file: &str) -> (String, Option<String>) {
    let mut parts = file.rsplitn(2, '.');
    let ext = parts.next().map(|s| s.to_ascii_lowercase());
    match parts.next() {
        Some(id) if !id.is_empty() => (id.to_string(), ext.filter(|e| e.len() <= 8)),
        _ => (file.to_string(), None),
    }
}

fn ext_from_filename(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 8 && ext.chars().all(|c| c.is_ascii_alphanumeric())
        })
}

fn mime_from_ext(ext: Option<&str>) -> Option<String> {
    let mime = match ext?.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        _ => return Some("application/octet-stream".into()),
    };
    Some(mime.to_string())
}

fn is_safe_link(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with('/')
        || lower.starts_with('#')
        || lower.starts_with("zentao-file://")
}

// ---------- 本地附件与远端 files 元数据 ----------

struct LocalAttachmentMeta {
    mime: Option<String>,
    size_bytes: Option<u64>,
}

/// 解析 `tasks.attachments`（JSON 数组的 data URL），只返回元数据。
fn parse_local_attachments(raw: &str) -> Vec<LocalAttachmentMeta> {
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let url = item.as_str()?;
            let rest = url.strip_prefix("data:")?;
            let (mime, data) = rest.split_once(";base64,")?;
            Some(LocalAttachmentMeta {
                mime: Some(mime.trim().to_string()).filter(|m| !m.is_empty()),
                size_bytes: Some(estimate_base64_bytes(data)),
            })
        })
        .collect()
}

/// 由 base64 字符串长度估算解码后的字节数（不真正解码）。
pub fn estimate_base64_bytes(data: &str) -> u64 {
    let len = data.trim().len() as u64;
    let padding = data
        .trim_end()
        .chars()
        .rev()
        .take_while(|c| *c == '=')
        .count() as u64;
    (len / 4).saturating_mul(3).saturating_sub(padding)
}

/// 从远端快照 JSON 里尽力解析 `files` / `storyFiles` 附件元数据。
/// 字段形态未经服务端契约证实，因此全部按可选字段防御式读取，解析不出就跳过。
pub fn parse_remote_files(raw: &serde_json::Value) -> Vec<RemoteFileMeta> {
    let mut out = Vec::new();
    for key in ["files", "storyFiles"] {
        let Some(array) = raw.get(key).and_then(|v| v.as_array()) else {
            continue;
        };
        for item in array {
            let file_id = item.get("id").and_then(value_to_string).or_else(|| {
                item.as_str()
                    .and_then(|s| s.trim().parse::<u64>().ok().map(|v| v.to_string()))
            });
            let filename = item
                .get("title")
                .and_then(value_to_string)
                .or_else(|| item.get("name").and_then(value_to_string))
                .or_else(|| item.get("filename").and_then(value_to_string));
            let ext = item
                .get("extension")
                .and_then(value_to_string)
                .or_else(|| item.get("ext").and_then(value_to_string))
                .or_else(|| filename.as_deref().and_then(ext_from_filename));
            let size_bytes = item.get("size").and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            });
            let mime = item
                .get("mime")
                .and_then(value_to_string)
                .or_else(|| mime_from_ext(ext.as_deref()));
            if file_id.is_none() && filename.is_none() {
                continue;
            }
            out.push(RemoteFileMeta {
                file_id,
                filename,
                ext,
                mime,
                size_bytes,
            });
        }
    }
    out
}

fn value_to_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// ---------- Markdown → 安全基础 HTML（发布方向） ----------

/// 把本地 Markdown 正文转换为禅道富文本字段可接受的基础 HTML。
/// 发布前用，确保「预览看到的」与「发出去的」一致；不追求完整 Markdown。
pub fn markdown_to_html(markdown: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let mut code_buffer = String::new();
    let mut paragraph: Vec<String> = Vec::new();
    let mut list: Option<(bool, Vec<String>)> = None;

    let flush_paragraph = |out: &mut String, paragraph: &mut Vec<String>| {
        if paragraph.is_empty() {
            return;
        }
        let text = paragraph.join(" ");
        out.push_str("<p>");
        out.push_str(&render_inline_html(&text));
        out.push_str("</p>");
        paragraph.clear();
    };
    let flush_list = |out: &mut String, list: &mut Option<(bool, Vec<String>)>| {
        if let Some((ordered, items)) = list.take() {
            let tag = if ordered { "ol" } else { "ul" };
            out.push('<');
            out.push_str(tag);
            out.push('>');
            for item in items {
                out.push_str("<li>");
                out.push_str(&render_inline_html(&item));
                out.push_str("</li>");
            }
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
    };

    for line in markdown.lines() {
        let trimmed = line.trim();
        if in_code {
            if trimmed.starts_with("```") {
                out.push_str("<pre><code");
                if !code_lang.is_empty() {
                    out.push_str(&format!(
                        " class=\"language-{}\"",
                        escape_html_attr(&code_lang)
                    ));
                }
                out.push('>');
                out.push_str(&escape_html(&code_buffer));
                out.push_str("</code></pre>");
                in_code = false;
                code_lang.clear();
                code_buffer.clear();
            } else {
                if !code_buffer.is_empty() {
                    code_buffer.push('\n');
                }
                code_buffer.push_str(line);
            }
            continue;
        }
        if trimmed.starts_with("```") {
            flush_paragraph(&mut out, &mut paragraph);
            flush_list(&mut out, &mut list);
            in_code = true;
            code_lang = trimmed.trim_start_matches('`').trim().to_string();
            continue;
        }
        if trimmed.is_empty() {
            flush_paragraph(&mut out, &mut paragraph);
            flush_list(&mut out, &mut list);
            continue;
        }
        if let Some((level, text)) = parse_heading(trimmed) {
            flush_paragraph(&mut out, &mut paragraph);
            flush_list(&mut out, &mut list);
            out.push_str(&format!(
                "<h{}>{}</h{}>",
                level,
                render_inline_html(text),
                level
            ));
            continue;
        }
        if trimmed == "---" || trimmed == "***" {
            flush_paragraph(&mut out, &mut paragraph);
            flush_list(&mut out, &mut list);
            out.push_str("<hr>");
            continue;
        }
        if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            flush_paragraph(&mut out, &mut paragraph);
            if list.as_ref().map(|(ordered, _)| *ordered).unwrap_or(false) {
                flush_list(&mut out, &mut list);
            }
            list.get_or_insert_with(|| (false, Vec::new()))
                .1
                .push(item.to_string());
            continue;
        }
        if let Some((num, item)) = parse_ordered_item(trimmed) {
            flush_paragraph(&mut out, &mut paragraph);
            let _ = num;
            if list.as_ref().map(|(ordered, _)| !*ordered).unwrap_or(false) {
                flush_list(&mut out, &mut list);
            }
            list.get_or_insert_with(|| (true, Vec::new()))
                .1
                .push(item.to_string());
            continue;
        }
        if let Some(quote) = trimmed.strip_prefix("> ") {
            flush_paragraph(&mut out, &mut paragraph);
            flush_list(&mut out, &mut list);
            out.push_str("<blockquote><p>");
            out.push_str(&render_inline_html(quote));
            out.push_str("</p></blockquote>");
            continue;
        }
        flush_list(&mut out, &mut list);
        paragraph.push(trimmed.to_string());
    }

    if in_code {
        out.push_str("<pre><code>");
        out.push_str(&escape_html(&code_buffer));
        out.push_str("</code></pre>");
    }
    flush_paragraph(&mut out, &mut paragraph);
    flush_list(&mut out, &mut list);
    out
}

fn parse_heading(line: &str) -> Option<(usize, &str)> {
    let level = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&level) && line.chars().nth(level) == Some(' ') {
        Some((level, line[level + 1..].trim()))
    } else {
        None
    }
}

fn parse_ordered_item(line: &str) -> Option<(u32, &str)> {
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let rest = &line[digits..];
    let rest = rest.strip_prefix(". ")?;
    Some((line[..digits].parse().ok()?, rest))
}

fn render_inline_html(text: &str) -> String {
    // 先整体转义，再恢复少量安全的行内标记；不解析原始 HTML，避免注入。
    let mut out = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '`' {
            if let Some(end) = find_char(&chars, i + 1, '`') {
                let code: String = chars[i + 1..end].iter().collect();
                out.push_str("<code>");
                out.push_str(&escape_html(&code));
                out.push_str("</code>");
                i = end + 1;
                continue;
            }
        }
        if c == '*' && chars.get(i + 1) == Some(&'*') {
            if let Some(end) = find_seq(&chars, i + 2, &['*', '*']) {
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str("<strong>");
                out.push_str(&render_inline_html(&inner));
                out.push_str("</strong>");
                i = end + 2;
                continue;
            }
        }
        if c == '*' {
            if let Some(end) = find_char(&chars, i + 1, '*') {
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str("<em>");
                out.push_str(&render_inline_html(&inner));
                out.push_str("</em>");
                i = end + 1;
                continue;
            }
        }
        if c == '[' {
            if let Some(close) = find_char(&chars, i + 1, ']') {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(paren) = find_char(&chars, close + 2, ')') {
                        let label: String = chars[i + 1..close].iter().collect();
                        let url: String = chars[close + 2..paren].iter().collect();
                        if is_safe_link(&url) {
                            out.push_str("<a href=\"");
                            out.push_str(&escape_html_attr(url.trim()));
                            out.push_str("\" target=\"_blank\" rel=\"noreferrer\">");
                            out.push_str(&escape_html(&label));
                            out.push_str("</a>");
                            i = paren + 1;
                            continue;
                        }
                    }
                }
            }
        }
        out.push_str(&escape_html(&c.to_string()));
        i += 1;
    }
    out
}

fn find_char(chars: &[char], from: usize, target: char) -> Option<usize> {
    (from..chars.len()).find(|&i| chars[i] == target)
}

fn find_seq(chars: &[char], from: usize, target: &[char]) -> Option<usize> {
    if target.len() == 2 {
        (from..chars.len().saturating_sub(1))
            .find(|&i| chars[i] == target[0] && chars[i + 1] == target[1])
    } else {
        None
    }
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn escape_html_attr(text: &str) -> String {
    escape_html(text).replace('\'', "&#39;")
}

// ---------- 文本工具 ----------

fn normalize_inline_space(text: &str) -> String {
    let replaced = text.replace('\u{00a0}', " ");
    let mut out = String::with_capacity(replaced.len());
    let mut last_space = false;
    for c in replaced.chars() {
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out
}

fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// 合并多余空行，保证块级元素之间恰有一个空行，并去掉首尾空白。
fn normalize_blank_lines(text: &str) -> String {
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_run = 0usize;
    for line in text.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !lines.is_empty() {
                lines.push("");
            }
        } else {
            blank_run = 0;
            lines.push(trimmed);
        }
    }
    while lines.last().map(|l| l.is_empty()).unwrap_or(false) {
        lines.pop();
    }
    lines.join("\n").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "site-42";
    const BASE: &str = "http://192.168.8.253:18888";

    fn md(html: &str) -> String {
        html_to_markdown(html, Some(SITE), Some(BASE)).0
    }

    #[test]
    fn parses_the_three_real_zentao_image_forms() {
        // 1) 列表接口未展开占位 + alt 路由（实体编码 &amp;）
        let unexpanded = r#"<p><img src="{91.png}" alt="index.php?m=file&amp;f=read&amp;t=png&amp;fileID=91" /></p>"#;
        // 2) 列表接口外包链接
        let wrapped = r#"<a href="/index.php?m=file&amp;f=read&amp;t=png&amp;fileID=81"><img src="{81.png}" alt="index.php?m=file&amp;f=read&amp;t=png&amp;fileID=81" /></a>"#;
        // 3) task get 已展开相对路径 + onload
        let expanded = r#"<p><img onload="setImageSize(this,0)" src="/index.php?m=file&f=read&t=png&fileID=91" alt="index.php?m=file&f=read&t=png&fileID=91" /></p>"#;

        for (html, file_id) in [(unexpanded, "91"), (wrapped, "81"), (expanded, "91")] {
            let (markdown, attachments) = html_to_markdown(html, Some(SITE), Some(BASE));
            assert!(
                markdown.contains(&format!("zentao-file://{}/{}.png", SITE, file_id)),
                "应改写为带站点作用域的占位: {markdown}"
            );
            assert!(!markdown.contains("<img"), "不得泄漏裸 img 标签");
            assert!(!markdown.contains("{"), "不得保留 {{N.ext}} 占位");
            let att = attachments
                .iter()
                .find(|a| a.file_id.as_deref() == Some(file_id))
                .expect("应解析出结构化图片引用");
            assert_eq!(att.source, "zentao");
            assert_eq!(att.read_state, "downloadable");
            assert!(att.can_fetch, "站内图片应可按需读取");
            assert_eq!(att.ext.as_deref(), Some("png"));
            assert_eq!(
                att.remote_path,
                Some(format!("/index.php?m=file&f=read&t=png&fileID={}", file_id))
            );
            assert_eq!(
                att.remote_url,
                Some(format!(
                    "{}/index.php?m=file&f=read&t=png&fileID={}",
                    BASE, file_id
                ))
            );
        }

        // 外包 <a> 只应保留图片，不得生成 `[![..](..)](..)` 嵌套图链。
        let (wrapped_md, _) = html_to_markdown(wrapped, Some(SITE), Some(BASE));
        assert!(
            !wrapped_md.contains("[!["),
            "外包链接不得生成嵌套图链: {wrapped_md}"
        );
    }

    #[test]
    fn strips_scripts_handlers_and_styles() {
        let html = r#"<p>正文<script>alert(1)</script><style>p{color:red}</style><img src="x" onerror="alert(2)"><a href="javascript:alert(3)">点我</a></p>"#;
        let markdown = md(html);
        assert!(!markdown.to_ascii_lowercase().contains("<script"));
        assert!(!markdown.contains("alert(1)"), "脚本内容不应保留");
        assert!(!markdown.to_ascii_lowercase().contains("<style"));
        assert!(!markdown.to_ascii_lowercase().contains("onerror"));
        assert!(!markdown.contains("javascript:"), "危险链接必须丢弃");
        assert!(markdown.contains("点我"), "安全链接文本仍保留");
    }

    #[test]
    fn converts_common_html_structure_to_markdown() {
        let html = r#"
            <h2>标题</h2>
            <p>正文 <strong>粗</strong> <em>斜</em> <code>let x</code></p>
            <ul><li>一</li><li>二</li></ul>
            <ol><li>第一步</li><li>第二步</li></ol>
            <blockquote>引用</blockquote>
            <pre><code class="language-rust">fn main() {}</code></pre>
            <table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>
            <p><a href="https://example.com">链接</a></p>
        "#;
        let markdown = md(html);
        assert!(markdown.contains("## 标题"));
        assert!(markdown.contains("**粗**"));
        assert!(markdown.contains("*斜*"));
        assert!(markdown.contains("`let x`"));
        assert!(markdown.contains("- 一"));
        assert!(markdown.contains("1. 第一步"));
        assert!(markdown.contains("> 引用"));
        assert!(markdown.contains("```rust"));
        assert!(markdown.contains("| A | B |"), "表格应保留: {markdown}");
        assert!(markdown.contains("[链接](https://example.com)"));
    }

    #[test]
    fn image_and_following_list_are_not_glued_together() {
        // CLI 的已知问题：`![..](..)1.根据...` 粘连。
        let html = r#"<p><img src="{91.png}" alt="index.php?m=file&amp;f=read&amp;t=png&amp;fileID=91" /></p><p>1.根据需求实现</p>"#;
        let markdown = md(html);
        assert!(
            !markdown.contains(")1.根据"),
            "图片不能与后文粘连: {markdown}"
        );
        assert!(
            markdown.contains("\n\n1.根据"),
            "图片后应有块级空行: {markdown}"
        );
    }

    #[test]
    fn unknown_file_id_becomes_explicit_placeholder() {
        let html = r#"<p><img src="{abc.png}" alt="index.php?m=file&amp;f=read&amp;t=png" /></p>"#;
        let markdown = md(html);
        assert!(
            markdown.contains("禅道图片占位") && markdown.contains("暂未识别文件ID"),
            "解析不出的站内图片必须保留明确占位: {markdown}"
        );
    }

    #[test]
    fn external_images_are_kept_and_tagged() {
        let html = r#"<p><img src="https://cdn.example.com/a.png" alt="外站" /></p>"#;
        let (markdown, attachments) = html_to_markdown(html, Some(SITE), Some(BASE));
        assert!(markdown.contains("![外站](https://cdn.example.com/a.png)"));
        assert!(attachments
            .iter()
            .any(|a| a.source == "external" && a.read_state == "external_url"));
    }

    #[test]
    fn content_hash_is_stable_and_format_sensitive() {
        let a = compute_content_hash("markdown", Some("abc"));
        let b = compute_content_hash("markdown", Some("abc"));
        let c = compute_content_hash("plain", Some("abc"));
        let d = compute_content_hash("markdown", None);
        assert_eq!(a, b);
        assert_ne!(a, c, "格式不同必须指纹不同");
        assert_ne!(a, d, "None 与空串必须区分");
        assert_eq!(a.len(), 64);
    }

    #[test]
    fn markdown_to_html_escapes_and_formats() {
        let html = markdown_to_html("# 标题\n\n正文 **粗** `<x>`\n\n- 一\n- 二");
        assert!(html.contains("<h1>标题</h1>"));
        assert!(html.contains("<strong>粗</strong>"));
        assert!(html.contains("&lt;x&gt;"), "行内代码必须转义");
        assert!(html.contains("<ul><li>一</li><li>二</li></ul>"));
        let malicious = markdown_to_html("<script>alert(1)</script>");
        assert!(!malicious.contains("<script>"), "原始 HTML 不得直通");
        assert!(malicious.contains("&lt;script&gt;"));
    }

    #[test]
    fn derive_view_merges_remote_files_and_local_attachments_without_base64() {
        let src = ContentSource {
            task_id: "task-1".into(),
            description: Some(
                r#"<p><img src="{91.png}" alt="index.php?m=file&amp;f=read&amp;t=png&amp;fileID=91" /></p>"#
                    .into(),
            ),
            content_format: Some("html".into()),
            raw_remote_html: Some("<p>raw</p>".into()),
            content_hash: Some("h1".into()),
            last_synced_desc_hash: Some("h0".into()),
            remote_desc_conflict: true,
            attachments_json: Some(
                r#"["data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/lZq9KAAAAABJRU5ErkJggg=="]"#
                    .into(),
            ),
            site_id: Some(SITE.into()),
            site_base_url: Some(BASE.into()),
            remote_id: Some("76".into()),
            remote_files: vec![RemoteFileMeta {
                file_id: Some("91".into()),
                filename: Some("截图.png".into()),
                ext: Some("png".into()),
                mime: Some("image/png".into()),
                size_bytes: Some(2048),
            }],
            cached_files: Vec::new(),
        };
        let view = derive_view(&src, true);
        assert_eq!(view.content_format, "html");
        assert!(view.local_edited, "hash 不同应判定本地编辑过");
        assert!(view.remote_desc_conflict);
        assert!(view.raw_remote_html.is_some());
        assert!(view
            .normalized_markdown
            .contains("zentao-file://site-42/91.png"));
        // 内联引用与 files 清单合并（按 file_id 去重），补齐文件名/大小。
        let zentao: Vec<_> = view
            .attachments
            .iter()
            .filter(|a| a.source == "zentao" && a.file_id.as_deref() == Some("91"))
            .collect();
        assert_eq!(zentao.len(), 1, "同一 fileID 不得重复");
        assert_eq!(zentao[0].filename.as_deref(), Some("截图.png"));
        assert_eq!(zentao[0].size_bytes, Some(2048));
        assert_eq!(zentao[0].read_state, "downloadable");
        assert!(zentao[0].can_fetch);
        // 本地附件只给元数据，URI 带任务作用域。
        let local = view
            .attachments
            .iter()
            .find(|a| a.source == "local")
            .expect("本地附件元数据");
        assert_eq!(local.read_state, "inline_base64");
        assert_eq!(local.uri, "wm://tasks/task-1/attachments/att-local-0");
        assert!(local.size_bytes.unwrap_or(0) > 0);
        // 序列化结果里绝不能出现 base64 正文。
        let json = serde_json::to_string(&view).unwrap();
        assert!(!json.contains("iVBORw0KGgo"), "元数据不得夹带 base64");
    }

    #[test]
    fn cached_file_marks_attachment_cached_and_stale_origin_marks_stale() {
        let base = ContentSource {
            task_id: "task-1".into(),
            description: Some(
                r#"<p><img src="{91.png}" alt="index.php?m=file&amp;f=read&amp;t=png&amp;fileID=91" /></p>"#
                    .into(),
            ),
            content_format: Some("html".into()),
            site_id: Some(SITE.into()),
            site_base_url: Some(BASE.into()),
            cached_files: vec![crate::models::integration::RemoteFileCacheRecord {
                site_id: SITE.into(),
                file_id: "91".into(),
                local_task_id: Some("task-1".into()),
                object_type: None,
                object_id: None,
                mime: "image/png".into(),
                size_bytes: 1234,
                sha256: "abc".into(),
                cache_key: "91-abc.png".into(),
                source: "zentao".into(),
                read_state: "cached".into(),
                site_origin: site_origin(BASE).unwrap(),
                principal_key: Some("alice@http://192.168.8.253:18888".into()),
                principal_account: Some("alice".into()),
                fetched_at: "2026-01-01T00:00:00+00:00".into(),
                expires_at: Some("2099-01-01T00:00:00+00:00".into()),
                last_verified_at: None,
            }],
            ..Default::default()
        };
        let view = derive_view(&base, false);
        let att = view
            .attachments
            .iter()
            .find(|a| a.file_id.as_deref() == Some("91"))
            .unwrap();
        assert_eq!(att.read_state, "cached");
        assert_eq!(att.cache_state, "cached");
        assert_eq!(att.cached_size_bytes, Some(1234));
        assert_eq!(att.cached_sha256.as_deref(), Some("abc"));

        // 站点改址后旧缓存不能继续显示为 cached。
        let mut stale = base.clone();
        stale.site_base_url = Some("http://other.example.com:18888".into());
        let view = derive_view(&stale, false);
        let att = view
            .attachments
            .iter()
            .find(|a| a.file_id.as_deref() == Some("91"))
            .unwrap();
        assert_eq!(att.read_state, "downloadable");
        assert_eq!(att.cache_state, "stale");

        // v15 旧记录（未绑定登录主体）同样按 stale 处理，交付前必须重新绑定。
        let mut unbound = base.clone();
        unbound.cached_files[0].principal_key = None;
        unbound.cached_files[0].principal_account = None;
        let view = derive_view(&unbound, false);
        let att = view
            .attachments
            .iter()
            .find(|a| a.file_id.as_deref() == Some("91"))
            .unwrap();
        assert_eq!(att.read_state, "downloadable");
        assert_eq!(att.cache_state, "stale");
    }
}
