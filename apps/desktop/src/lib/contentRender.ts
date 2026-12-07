import DOMPurify from 'dompurify';
import { marked } from 'marked';

/**
 * 统一的安全渲染入口。所有正文（后端派生的 normalized Markdown）都必须经过这里，
 * 禁止任何路径把远端原始 HTML 直接灌进 v-html。
 *
 * 站内禅道图片在后端已被改写为 `![附件 #91](zentao-file://<site>/91.png)`，
 * 这里把它们替换成紧凑占位徽标，彻底消除裂图与裸 HTML 泄漏。
 */

const ZENTAO_IMG_RE = /!\[([^\]]*)\]\(zentao-file:\/\/([^/)\s]+)\/([^)\s]+)\)/g;

const ALLOWED_TAGS = [
  'p', 'br', 'strong', 'b', 'em', 'i', 'u', 's', 'del', 'code', 'pre',
  'blockquote', 'ul', 'ol', 'li', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6',
  'hr', 'a', 'img', 'span', 'div', 'table', 'thead', 'tbody', 'tr', 'th', 'td',
  'sup', 'sub',
];

const ALLOWED_ATTR = [
  'href', 'title', 'alt', 'src', 'class', 'target', 'rel', 'colspan', 'rowspan',
];

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function fileLabel(file: string): string {
  const id = file.replace(/\.[^.]+$/, '');
  return id || file;
}

function zentaoPlaceholder(_alt: string, _siteId: string, file: string): string {
  const id = fileLabel(file);
  return (
    `<span class="zentao-img-badge" title="禅道站内图片，可在附件区按需读取">` +
    `📷 附件 #${escapeHtml(id)}` +
    `<span class="zentao-img-hint">（禅道站内图片，可在下方按需读取）</span>` +
    `</span>`
  );
}

/** 把后端占位语法替换为安全的行内徽标（在交给 marked 之前）。 */
function replaceZentaoImages(markdown: string): string {
  return markdown.replace(ZENTAO_IMG_RE, (_match, alt: string, siteId: string, file: string) =>
    zentaoPlaceholder(alt, siteId, file)
  );
}

export function sanitizeHtml(html: string): string {
  return DOMPurify.sanitize(html, {
    ALLOWED_TAGS,
    ALLOWED_ATTR,
    ALLOW_DATA_ATTR: false,
    FORBID_TAGS: ['script', 'style', 'iframe', 'object', 'embed', 'form', 'input', 'link', 'meta', 'base'],
    FORBID_ATTR: ['style', 'onerror', 'onload', 'onclick'],
  });
}

/** 渲染 Markdown 为安全 HTML。breaks 仅用于真正的 Markdown/纯文本源。 */
export function renderSafeMarkdown(markdown: string, breaks = false): string {
  if (!markdown) return '';
  const prepared = replaceZentaoImages(markdown);
  const html = marked.parse(prepared, { gfm: true, breaks }) as string;
  return sanitizeHtml(html);
}

/** 纯文本源：转义后保留换行，不做 Markdown 解释。 */
export function renderSafePlain(text: string): string {
  if (!text) return '';
  return text
    .split('\n')
    .map((line) => escapeHtml(line))
    .join('<br>');
}

/**
 * 按 content_format 选择渲染策略：
 * - html/unknown 优先使用后端派生的 normalized Markdown（description_markdown）；
 * - markdown 使用 description；
 * - plain 只做转义与换行。
 */
export function renderTaskSummary(task: {
  description?: string | null;
  description_markdown?: string | null;
  content_format?: string | null;
}): string {
  const format = (task.content_format || '').toLowerCase();
  const raw = task.description ?? '';
  if (format === 'plain') return renderSafePlain(raw);
  if (format === 'html' || format === 'unknown') {
    const derived = task.description_markdown;
    if (derived != null) return renderSafeMarkdown(derived, false);
    // 后端未派生（例如遗留空正文）：按纯文本兜底，绝不把 HTML 当 Markdown。
    return renderSafePlain(raw);
  }
  return renderSafeMarkdown(raw, true);
}
