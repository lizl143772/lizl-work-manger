// 受控远端附件读取助手（由 Rust 以 `node --input-type=module` 启动，脚本经 stdin 传入）。
//
// 凭据来源：只使用官方 `zentao-api` SDK 的 profile provider 读取 CLI 自己保存的登录
// profile；token 只存在于本进程内，绝不打印到 stdout/stderr，也不写入磁盘。
//
// 安全边界：
// - 只请求调用方给定的站点 origin + 固定 API 路径 `/api.php/v2/files/<id>/download`；
// - `redirect: 'manual'`，绝不跟随重定向，也不把 Token 发往其他 origin；
// - 登录页 302/401 明确返回 AUTH_REQUIRED；HTML/SVG/JSON 不当作图片；
// - 流式读取并在 maxBytes 处中止（默认由 Rust 传入 2 MiB，硬上限 5 MiB）；
// - 成功时把字节原子写入调用方给定的临时文件，只输出安全元数据。

import { writeFile, rename } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';

const env = process.env;
const siteUrl = (env.WM_FILE_SITE_URL || '').trim();
const fileId = (env.WM_FILE_FILE_ID || '').trim();
const maxBytes = Number(env.WM_FILE_MAX_BYTES || '0');
const timeoutMs = Number(env.WM_FILE_TIMEOUT_MS || '30000');
const outPath = (env.WM_FILE_OUT || '').trim();
const profileRef = (env.WM_FILE_PROFILE || '').trim();
const account = (env.WM_FILE_ACCOUNT || '').trim();
const sdkEntry = (env.WM_FILE_SDK || '').trim();

function emit(payload) {
  process.stdout.write(JSON.stringify(payload) + '\n');
}

function fail(code, message) {
  emit({ ok: false, code, message: String(message || code).slice(0, 500) });
  process.exit(2);
}

function normalizeSite(value) {
  return String(value || '').trim().replace(/\/+$/, '').toLowerCase();
}

if (!siteUrl || !fileId || !outPath || !Number.isFinite(maxBytes) || maxBytes <= 0) {
  fail('VALIDATION_ERROR', '缺少站点/文件/输出/字节上限参数');
}
if (!/^\d+$/.test(fileId)) {
  fail('VALIDATION_ERROR', 'fileID 必须是数字');
}

let mod;
try {
  mod = sdkEntry ? await import(pathToFileURL(sdkEntry).href) : await import('zentao-api');
} catch (e) {
  fail('REMOTE_FILE_UNSUPPORTED', `无法加载官方 zentao-api SDK：${e && e.code ? e.code : 'import_failed'}`);
}

const { ZentaoClient, getAllProfiles } = mod;

async function pickProfileKey() {
  let profiles = [];
  try {
    profiles = await getAllProfiles();
  } catch (e) {
    fail('AUTH_REQUIRED', `无法读取禅道 CLI 登录 profile：${e && e.code ? e.code : 'profile_store_unavailable'}`);
  }
  const wanted = normalizeSite(siteUrl);
  if (profileRef) {
    const exact = profiles.find(
      (p) => p.key === profileRef || p.account === profileRef
    );
    if (exact) return exact.key;
  }
  const byServer = profiles.filter((p) => normalizeSite(p.server) === wanted);
  if (byServer.length > 0) {
    if (account) {
      const byAccount = byServer.find((p) => p.account === account);
      if (byAccount) return byAccount.key;
    }
    return byServer[0].key;
  }
  fail(
    'AUTH_REQUIRED',
    '未找到与该站点匹配的已登录禅道 profile；请先运行 `zentao login` 登录该站点后重试'
  );
}

let client;
try {
  const key = await pickProfileKey();
  client = await ZentaoClient.fromProfile(key, { activate: false });
} catch (e) {
  if (e && e.code && String(e.code).startsWith('E_')) {
    fail('AUTH_REQUIRED', `恢复禅道登录态失败（${e.code}）；请重新运行 zentao login`);
  }
  fail('AUTH_REQUIRED', '恢复禅道登录态失败；请重新运行 zentao login');
}
if (!client || !client.token) {
  fail('AUTH_REQUIRED', '禅道登录态缺少 token；请重新运行 zentao login');
}

const base = siteUrl.replace(/\/+$/, '');
const url = `${base}/api.php/v2/files/${encodeURIComponent(fileId)}/download`;
let origin;
try {
  origin = new URL(base).origin;
  if (new URL(url).origin !== origin) throw new Error('origin_mismatch');
} catch {
  fail('VALIDATION_ERROR', '站点地址非法');
}

const controller = new AbortController();
const timer = setTimeout(() => controller.abort(), Number.isFinite(timeoutMs) && timeoutMs > 0 ? timeoutMs : 30000);
timer.unref?.();

try {
  const res = await fetch(url, {
    method: 'GET',
    headers: {
      Token: client.token,
      Accept: 'image/png, image/jpeg, image/gif, image/webp, image/bmp, application/octet-stream',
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
    fail('AUTH_REQUIRED', '禅道登录态无效或已过期；请重新运行 zentao login');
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
  if (/text\/html|image\/svg|application\/json|text\/plain/i.test(contentType)) {
    await res.body?.cancel();
    fail('UNSUPPORTED_MEDIA_TYPE', '远端返回的是登录页/文本/可执行内容，不是位图');
  }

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
    if (total > maxBytes) {
      try {
        await reader.cancel();
      } catch {}
      fail('TOO_LARGE', `远端附件超过本次上限 ${maxBytes} 字节`);
    }
    chunks.push(Buffer.from(value));
  }
  const buffer = Buffer.concat(chunks, total);
  const part = `${outPath}.part`;
  await writeFile(part, buffer);
  await rename(part, outPath);
  emit({ ok: true, status: res.status, contentType, bytes: total });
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
