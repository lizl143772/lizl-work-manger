// 受控远端附件读取助手（由 Rust 以 `node --input-type=module` 启动，脚本经 stdin 传入）。
//
// 凭据来源：只使用官方 `zentao-api` SDK 的 profile provider 读取 CLI 自己保存的登录
// profile；token 只存在于本进程内，绝不打印到 stdout/stderr，也不写入磁盘。
//
// 安全边界（item114 r2）：
// - 站点身份一律复用官方 `normalizeSiteUrl`（scheme/host/port/basePath 完整匹配）；
// - 显式 profile_ref / 简写 account / byServer / 默认选择都必须匹配站点完整身份；
//   候选歧义直接拒绝，绝不 `find`/`first` 猜测，也不回退到另一个账号；
// - 选定 profile 后再构造固定 API 路径，并再次断言目标 URL 属于该 profile 站点；
// - `redirect: 'manual'`，绝不跟随重定向，也不把 Token 发往其他 origin；
// - 登录页 302/401 明确返回 AUTH_REQUIRED；HTML/SVG/文本不当作图片；
// - 下载流式读取并在 maxBytes 处中止；元数据只白名单提取 id/title/extension/
//   objectType/objectID，绝不读取/输出远端 `size`（那是服务器路径）。
//
// 模式：`download`（默认，写临时文件）或 `metadata`（只输出白名单元数据）。

import { writeSync } from 'node:fs';
import { writeFile, rename } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';

const env = process.env;
const mode = (env.WM_FILE_MODE || 'download').trim().toLowerCase();
const siteUrl = (env.WM_FILE_SITE_URL || '').trim();
const fileId = (env.WM_FILE_FILE_ID || '').trim();
const maxBytes = Number(env.WM_FILE_MAX_BYTES || '0');
const timeoutMs = Number(env.WM_FILE_TIMEOUT_MS || '30000');
const outPath = (env.WM_FILE_OUT || '').trim();
const profileRef = (env.WM_FILE_PROFILE || '').trim();
const account = (env.WM_FILE_ACCOUNT || '').trim();
const sdkEntry = (env.WM_FILE_SDK || '').trim();

const METADATA_MAX_BYTES = 256 * 1024;

function emit(payload) {
  // 同步写 fd 1：避免 process.exit 前异步 stdout 未刷新导致 JSON 被截断。
  writeSync(1, JSON.stringify(payload) + '\n');
}

function fail(code, message) {
  emit({ ok: false, code, message: String(message || code).slice(0, 500) });
  process.exit(2);
}

function loginHint(site) {
  return `请运行 zentao auth login --server ${site}（该命令默认不切换当前账号；确需切换时再显式加 --select）`;
}

if (mode !== 'download' && mode !== 'metadata') {
  fail('VALIDATION_ERROR', 'WM_FILE_MODE 只支持 download / metadata');
}
if (!siteUrl || !fileId) {
  fail('VALIDATION_ERROR', '缺少站点/文件参数');
}
if (!/^\d+$/.test(fileId)) {
  fail('VALIDATION_ERROR', 'fileID 必须是数字');
}
if (mode === 'download' && (!outPath || !Number.isFinite(maxBytes) || maxBytes <= 0)) {
  fail('VALIDATION_ERROR', '缺少输出文件/字节上限参数');
}
if (!sdkEntry) {
  fail('REMOTE_FILE_UNSUPPORTED', '无法定位官方 zentao-api SDK；请安装或修复 zentao-cli');
}

let mod;
let normalizeSiteUrl;
try {
  const sdkUrl = pathToFileURL(sdkEntry).href;
  mod = await import(sdkUrl);
  ({ normalizeSiteUrl } = await import(new URL('./utils/index.js', sdkUrl).href));
} catch (e) {
  fail('REMOTE_FILE_UNSUPPORTED', `无法加载官方 zentao-api SDK：${e && e.code ? e.code : 'import_failed'}`);
}

const { ZentaoClient, getAllProfiles } = mod;

let wantedSite;
try {
  wantedSite = normalizeSiteUrl(siteUrl);
} catch {
  fail('VALIDATION_ERROR', '站点地址非法（需要 http/https、无 query/hash）');
}

function normalizeProfileSite(profile) {
  try {
    return normalizeSiteUrl(profile.server);
  } catch {
    return null;
  }
}

async function pickProfile() {
  let profiles = [];
  try {
    profiles = await getAllProfiles();
  } catch (e) {
    fail('AUTH_REQUIRED', `无法读取禅道 CLI 登录 profile：${e && e.code ? e.code : 'profile_store_unavailable'}`);
  }
  const sameSite = (p) => normalizeProfileSite(p) === wantedSite;
  let chosen;

  if (profileRef) {
    const exact = profiles.find((p) => p.key === profileRef);
    if (exact) {
      if (!sameSite(exact)) {
        fail(
          'AUTH_REQUIRED',
          `指定的 profile 属于其他站点（${normalizeProfileSite(exact) || 'unknown'}），不是当前站点；${loginHint(wantedSite)}`
        );
      }
      chosen = exact;
    } else {
      const byAccount = profiles.filter((p) => p.account === profileRef);
      if (byAccount.length === 0) {
        fail('AUTH_REQUIRED', `未找到账号「${profileRef}」的登录 profile；${loginHint(wantedSite)}`);
      }
      const candidates = byAccount.filter(sameSite);
      if (candidates.length === 0) {
        fail(
          'AUTH_REQUIRED',
          `账号「${profileRef}」的登录 profile 不属于当前站点 ${wantedSite}；${loginHint(wantedSite)}`
        );
      }
      if (candidates.length > 1) {
        fail(
          'AUTH_REQUIRED',
          `账号「${profileRef}」在当前站点存在多个 profile，无法唯一确定；请在站点设置中填写完整的 account@server key`
        );
      }
      chosen = candidates[0];
    }
  } else {
    let candidates = profiles.filter(sameSite);
    if (account) {
      candidates = candidates.filter((p) => p.account === account);
      if (candidates.length === 0) {
        fail(
          'AUTH_REQUIRED',
          `当前站点没有账号「${account}」的登录 profile；${loginHint(wantedSite)}`
        );
      }
    }
    if (candidates.length === 0) {
      fail('AUTH_REQUIRED', `未找到与当前站点匹配的已登录 profile；${loginHint(wantedSite)}`);
    }
    if (candidates.length > 1) {
      fail(
        'AUTH_REQUIRED',
        `当前站点存在多个账号 profile，无法唯一确定；请在站点设置中填写 account 或完整的 account@server key`
      );
    }
    chosen = candidates[0];
  }

  if (account && chosen.account !== account) {
    fail(
      'AUTH_REQUIRED',
      `所选 profile 的账号「${chosen.account}」与站点配置账号「${account}」不一致，拒绝回退到其它账号`
    );
  }
  return chosen;
}

let client;
let principal;
try {
  const chosen = await pickProfile();
  const profileSite = normalizeProfileSite(chosen);
  if (!profileSite || profileSite !== wantedSite) {
    fail('AUTH_REQUIRED', '所选 profile 与当前站点完整身份不一致，拒绝使用其凭据');
  }
  client = await ZentaoClient.fromProfile(chosen.key, { activate: false });
  principal = { account: chosen.account, server: profileSite, key: chosen.key };
} catch (e) {
  if (e && e.code && String(e.code).startsWith('E_')) {
    fail('AUTH_REQUIRED', `恢复禅道登录态失败（${e.code}）；${loginHint(wantedSite)}`);
  }
  fail('AUTH_REQUIRED', `恢复禅道登录态失败；${loginHint(wantedSite)}`);
}
if (!client || !client.token) {
  fail('AUTH_REQUIRED', `禅道登录态缺少 token；${loginHint(wantedSite)}`);
}

// 目标 URL 必须严格属于选中 profile 的站点 + 固定 API 路径；在附加 Token 前再断言。
function buildTargetUrl(profileSite, kind) {
  const parsed = new URL(profileSite);
  const basePath = parsed.pathname === '/' ? '' : parsed.pathname.replace(/\/+$/, '');
  const apiPath = `/api.php/v2/files/${encodeURIComponent(fileId)}${
    kind === 'metadata' ? '' : '/download'
  }`;
  const targetUrl = `${profileSite}${apiPath}`;
  const target = new URL(targetUrl);
  const expectedPath = `${basePath}${apiPath}`;
  if (target.origin !== parsed.origin || target.pathname !== expectedPath) {
    fail('VALIDATION_ERROR', '目标 URL 不属于选中 profile 的站点/固定 API 范围');
  }
  return targetUrl;
}

const targetUrl = buildTargetUrl(principal.server, mode);

const controller = new AbortController();
const timer = setTimeout(
  () => controller.abort(),
  Number.isFinite(timeoutMs) && timeoutMs > 0 ? timeoutMs : 30000
);
timer.unref?.();

async function readLimited(res, limit) {
  const reader = res.body?.getReader();
  if (!reader) {
    fail('REMOTE_UNAVAILABLE', '远端响应没有可读取的响应体');
  }
  const chunks = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > limit) {
      try {
        await reader.cancel();
      } catch {}
      return { tooLarge: true, total, buffer: null };
    }
    chunks.push(Buffer.from(value));
  }
  return { tooLarge: false, total, buffer: Buffer.concat(chunks, total) };
}

try {
  const isMetadata = mode === 'metadata';
  const res = await fetch(targetUrl, {
    method: 'GET',
    headers: {
      Token: client.token,
      Accept: isMetadata
        ? 'application/json'
        : 'image/png, image/jpeg, image/gif, image/webp, image/bmp, application/octet-stream',
    },
    redirect: 'manual',
    signal: controller.signal,
  });

  if (res.status >= 300 && res.status < 400) {
    await res.body?.cancel();
    fail('AUTH_REQUIRED', '站点返回登录/重定向（未跟随）；请确认已登录且有权访问该附件');
  }
  if (res.status === 401) {
    await res.body?.cancel();
    fail('AUTH_REQUIRED', `禅道登录态无效或已过期；${loginHint(wantedSite)}`);
  }
  if (res.status === 403) {
    await res.body?.cancel();
    fail('FORBIDDEN', '当前账号无权读取该附件');
  }
  if (res.status === 404) {
    await res.body?.cancel();
    fail('NOT_FOUND', '远端附件不存在（可能已被删除）');
  }
  if (!res.ok) {
    await res.body?.cancel();
    fail('REMOTE_UNAVAILABLE', `远端附件接口返回 HTTP ${res.status}`);
  }

  const contentType = res.headers.get('content-type') || '';

  if (isMetadata) {
    if (/text\/html|text\/plain|image\/svg/i.test(contentType)) {
      await res.body?.cancel();
      fail('AUTH_REQUIRED', `远端返回登录页/文本而不是文件元数据；${loginHint(wantedSite)}`);
    }
    if (contentType && !/application\/json/i.test(contentType)) {
      await res.body?.cancel();
      fail('UNSUPPORTED_MEDIA_TYPE', '远端文件元数据不是 JSON');
    }
    const body = await readLimited(res, METADATA_MAX_BYTES);
    if (body.tooLarge || !body.buffer) {
      fail('REMOTE_UNAVAILABLE', '远端文件元数据响应过大');
    }
    let obj;
    try {
      obj = JSON.parse(body.buffer.toString('utf8'));
    } catch {
      fail('REMOTE_UNAVAILABLE', '远端文件元数据不是合法 JSON');
    }
    if (!obj || obj.status === 'fail' || typeof obj.file !== 'object' || obj.file === null) {
      fail('REMOTE_UNAVAILABLE', '远端文件元数据响应无效');
    }
    const file = obj.file;
    const returnedId = file.id !== undefined && file.id !== null ? String(file.id) : '';
    if (returnedId && returnedId !== fileId) {
      fail('NOT_FOUND', '远端返回的文件 ID 与请求不一致');
    }
    // 白名单：只取身份/归属所需字段；绝不读取 `size`（服务器路径）。
    emit({
      ok: true,
      metadata: {
        fileId: returnedId || fileId,
        filename: typeof file.title === 'string' ? file.title : undefined,
        extension: typeof file.extension === 'string' ? file.extension : undefined,
        objectType: typeof file.objectType === 'string' ? file.objectType : undefined,
        objectID:
          file.objectID !== undefined && file.objectID !== null
            ? String(file.objectID)
            : undefined,
      },
      principal,
    });
    process.exit(0);
  }

  if (/text\/html|image\/svg|application\/json|text\/plain/i.test(contentType)) {
    await res.body?.cancel();
    fail('UNSUPPORTED_MEDIA_TYPE', '远端返回的是登录页/文本/可执行内容，不是位图');
  }
  const body = await readLimited(res, maxBytes);
  if (body.tooLarge || !body.buffer) {
    fail('TOO_LARGE', `远端附件超过本次上限 ${maxBytes} 字节`);
  }
  const part = `${outPath}.part`;
  await writeFile(part, body.buffer);
  await rename(part, outPath);
  emit({ ok: true, status: res.status, contentType, bytes: body.total, principal });
  process.exit(0);
} catch (e) {
  if (e && (e.name === 'AbortError' || e.code === 'ABORT_ERR')) {
    fail('REMOTE_UNAVAILABLE', '读取远端附件超时');
  }
  const status = e && e.details && e.details.status;
  if (status === 401) fail('AUTH_REQUIRED', '禅道登录态无效或已过期');
  if (status === 403) fail('FORBIDDEN', '当前账号无权读取该附件');
  if (status === 404) fail('NOT_FOUND', '远端附件不存在');
  fail('REMOTE_UNAVAILABLE', `读取远端附件失败（${(e && e.code) || 'network_error'}）`);
}
