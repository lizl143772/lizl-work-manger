<script setup lang="ts">
import { ref, computed, watch, nextTick, onMounted, onBeforeUnmount } from 'vue';
import type { Task, TaskStatus, TaskUpdateInput, TaskContentView, TaskContentAttachment, TaskActivity } from '../types/task';
import { stageLabel } from '../types/task';
import { useTaskStore } from '../stores/taskStore';
import { useUiStore } from '../stores/uiStore';
import { useProjectStore } from '../stores/projectStore';
import { useIntegrationStore } from '../stores/integrationStore';
import { api } from '../lib/api';
import { taskDurationText } from '../lib/duration';
import { remoteSourceLabel } from '../lib/remoteSource';
import { renderSafeMarkdown, renderSafePlain } from '../lib/contentRender';
import SubtaskSection from './SubtaskSection.vue';
import TaskTimeModal from './TaskTimeModal.vue';
import PublishTaskDialog from './PublishTaskDialog.vue';
import {
  Circle, PlayCircle, CheckCircle2, X, Calendar, Flag, Trash2, Clock, FolderInput,
  Link2, CloudUpload, StickyNote, Search, ExternalLink, BookOpen, Pencil, Image as ImageIcon,
  Bot, Activity, Tag,
} from 'lucide-vue-next';
import Vditor from 'vditor';
import 'vditor/dist/index.css';

const props = defineProps<{ taskId: string | null }>();
const emit = defineEmits<{ close: [] }>();

const taskStore = useTaskStore();
const uiStore = useUiStore();
const projectStore = useProjectStore();
const integrationStore = useIntegrationStore();

/** 抽屉里展示的任务；优先用列表里的最新对象，非列表视图（看板/我的待办）则用 fullTask */
const task = computed<Task | null>(() => {
  if (!props.taskId) return null;
  const fromList = taskStore.tasks.find(t => t.id === props.taskId);
  if (fromList) return fromList;
  if (fullTask.value?.id === props.taskId) return fullTask.value;
  return null;
});

watch(
  () => props.taskId,
  (id) => {
    if (id && projectStore.isTaskListView && taskStore.tasks.length > 0 && !taskStore.tasks.some(t => t.id === id)) {
      emit('close');
    }
  }
);

const close = () => emit('close');

// ---------- 全量详情 / 附件 / 活动时间线 ----------
// 列表只返回摘要（附件为 null），抽屉打开时按需取全量附件，避免列表携带大字段。

const fullTask = ref<Task | null>(null);
const noteBuffer = ref('');
const activities = ref<TaskActivity[]>([]);

async function loadFullTask() {
  const id = props.taskId;
  if (!id) {
    fullTask.value = null;
    activities.value = [];
    return;
  }
  try {
    const [loaded, acts] = await Promise.all([
      api.getTask(id),
      api.listTaskActivities(id, 100).catch(() => [] as TaskActivity[]),
    ]);
    if (props.taskId !== id) return;
    fullTask.value = loaded;
    noteBuffer.value = loaded.personal_note ?? '';
    activities.value = acts;
    editTitle.value = loaded.title;
  } catch {
    fullTask.value = null;
    activities.value = [];
  }
}

function activityKindLabel(kind: string): string {
  switch (kind) {
    case 'claim': return '认领';
    case 'stage': return '阶段';
    case 'progress': return '进度';
    case 'log': return '日志';
    case 'request_owner': return '请求确认';
    case 'complete': return '完成';
    default: return kind;
  }
}

// ---------- 远端关联 / 个人备注 ----------

const showPublish = ref(false);
const showBind = ref(false);
const bindSiteId = ref('');
const bindRemoteId = ref('');
const binding = ref(false);

async function savePersonalNote() {
  const t = task.value;
  if (!t) return;
  const value = noteBuffer.value.trim();
  if ((value || null) === (t.personal_note || null)) return;
  try {
    await taskStore.updateDetails(t.id, { personal_note: value || null });
    uiStore.showMessage('个人备注已保存（不会写入禅道正文）', 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '保存个人备注失败', 'error');
  }
}

async function bindExisting() {
  const t = task.value;
  if (!t) return;
  const siteId = bindSiteId.value || integrationStore.defaultSite?.id || '';
  const remoteId = bindRemoteId.value.trim();
  if (!siteId || !remoteId) {
    uiStore.showMessage('请选择站点并填写远端任务编号', 'error');
    return;
  }
  binding.value = true;
  try {
    // 若该任务有 unknown/failed 的发布操作，绑定成功后一并接回原 operation。
    await integrationStore.loadOperations().catch(() => {});
    const pending = integrationStore.operations.find(
      o => o.task_id === t.id && ['unknown', 'pending', 'sending', 'failed'].includes(o.status)
    );
    const res = await integrationStore.bindRemoteTask({
      task_id: t.id,
      site_id: siteId,
      remote_id: remoteId,
      expected_revision: t.revision,
      operation_id: pending?.operation_id,
    });
    uiStore.showMessage(`已绑定禅道任务 #${res.remote.remote_id}`, 'success');
    showBind.value = false;
    bindRemoteId.value = '';
    await taskStore.loadTasks();
    await loadFullTask();
  } catch (e: any) {
    uiStore.showMessage(e.message || '绑定失败', 'error');
  } finally {
    binding.value = false;
  }
}

async function openRemote(url: string | null | undefined) {
  if (!url) return;
  try {
    await api.openExternalUrl(url);
  } catch (e: any) {
    uiStore.showMessage(e.message || '打开链接失败', 'error');
  }
}

async function onPublished() {
  showPublish.value = false;
  await taskStore.loadTasks();
  await loadFullTask();
}

const remoteStateLabel = computed(() => {
  if (task.value?.remote?.availability === 'inaccessible') return '不可访问';
  const state = task.value?.remote?.remote_state;
  switch (state) {
    case 'todo': return '未开始';
    case 'in_progress': return '进行中';
    case 'paused': return '已暂停';
    case 'completed': return '已完成';
    case 'closed_done': return '已关闭·完成';
    case 'cancelled': return '已取消';
    case 'closed_cancel': return '已关闭·取消';
    default: return task.value?.remote?.raw_status || '状态未知';
  }
});

/** 来源标签（禅道同步/禅道关联/本地发布/手动绑定），与列表卡片一致 */
const sourceLabel = computed(() =>
  task.value?.remote ? remoteSourceLabel(task.value.remote) : ''
);

// ---------- 标题 ----------

const editTitle = ref('');

watch(
  () => task.value?.id,
  () => {
    editTitle.value = task.value?.title ?? '';
  },
  { immediate: true }
);

async function saveTitle() {
  const t = task.value;
  if (!t) return;
  const title = editTitle.value.trim();
  if (!title || title === t.title) {
    editTitle.value = t.title;
    return;
  }
  try {
    await taskStore.updateDetails(t.id, { title });
  } catch (e: any) {
    uiStore.showMessage(e.message || '重命名失败', 'error');
    editTitle.value = t.title;
  }
}

// ---------- 描述（Vditor） ----------

const vditorContainer = ref<HTMLElement | null>(null);
let vditorInstance: Vditor | null = null;
const descBuffer = ref('');

// ---------- 统一内容视图：阅读 / 编辑双模式 ----------
// 同步任务默认「阅读」，避免把远端 HTML 灌进 Vditor IR；本地新建/空正文默认「编辑」。
const contentView = ref<TaskContentView | null>(null);
const contentLoading = ref(false);
/** 正文接口失败时保留抽屉并给出重试入口，不能因为加载失败让整个详情消失 */
const contentError = ref<string | null>(null);
const mode = ref<'read' | 'edit'>('read');
const showRaw = ref(false);
const conflictDismissed = ref(false);
/** 内容请求序号：切任务/重载时递增，过期响应必须丢弃，避免跨任务串写/串显。 */
let loadSeq = 0;

const readHtml = computed(() => {
  const view = contentView.value;
  if (!view) return '';
  if (view.content_format === 'plain') {
    return renderSafePlain(view.normalized_markdown);
  }
  return renderSafeMarkdown(view.normalized_markdown, false);
});

/** 禅道站内图片（需登录查看）：渲染为结构化占位卡片，不直接 <img src>。 */
const zentaoAttachments = computed(() =>
  (contentView.value?.attachments ?? []).filter((a) => a.source === 'zentao')
);
const externalAttachments = computed(() =>
  (contentView.value?.attachments ?? []).filter((a) => a.source === 'external')
);

// ---------- 禅道图片按需读取（受控资源 → Blob URL） ----------
// 不直接 <img src="远端 URL">：只通过后端受控命令取回字节，前端转 Blob URL 展示；
// 切任务/卸载时统一 revoke，避免内存泄漏；每次请求带序号，迟到响应直接丢弃。
const zentaoImageUrls = ref<Record<string, string>>({});
const zentaoImageLoading = ref<Record<string, boolean>>({});
const zentaoImageErrors = ref<Record<string, string>>({});
// 全局代次：切任务/卸载时递增，任何旧请求立即过期；每个附件再有独立序号防重复点击。
let imageGeneration = 0;
const imageRequestSeq: Record<string, number> = {};

function resetZentaoImages() {
  imageGeneration++;
  for (const url of Object.values(zentaoImageUrls.value)) {
    try { URL.revokeObjectURL(url); } catch { /* ignore */ }
  }
  zentaoImageUrls.value = {};
  zentaoImageLoading.value = {};
  zentaoImageErrors.value = {};
  for (const key of Object.keys(imageRequestSeq)) delete imageRequestSeq[key];
}

// 任务切换：重置阅读/编辑态与图片缓存，再重新拉取全量详情与正文。
// 必须放在它引用的 contentView/mode/showRaw/conflictDismissed/resetZentaoImages 之后：
// immediate 回调在 setup 期间同步执行，提前注册会命中这些 const 的暂时性死区（TDZ），
// 导致 TaskDetailDrawer 整个 setup 失败、抽屉无法打开。
watch(
  () => props.taskId,
  (id, oldId) => {
    noteBuffer.value = task.value?.personal_note ?? '';
    if (id !== oldId) {
      showRaw.value = false;
      conflictDismissed.value = false;
      contentView.value = null;
      contentError.value = null;
      resetZentaoImages();
      // 切到「阅读」先看内容；loadContent 会为纯本地空任务自动切到编辑。
      mode.value = 'read';
    }
    loadFullTask();
    loadContent();
  },
  { immediate: true }
);

function base64ToBlobUrl(base64: string, mime: string): string {
  const binary = atob(base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return URL.createObjectURL(new Blob([bytes], { type: mime || 'application/octet-stream' }));
}

function attachmentErrorMessage(e: any): string {
  const code = String(e?.code ?? e?.message ?? '');
  if (code.includes('AUTH_REQUIRED')) {
    return '禅道登录态无效或未登录：请运行 zentao auth login --server <站点地址> 登录该站点（默认不切换当前账号；确需切换时再显式加 --select）后重试';
  }
  if (code.includes('SITE_CHANGED')) return '站点配置已停用/改址/换账号，请刷新任务后重试';
  if (code.includes('FORBIDDEN')) return '当前账号无权读取该附件';
  if (code.includes('NOT_FOUND')) return '远端附件不存在（可能已被删除）';
  if (code.includes('TOO_LARGE')) return '图片超过大小上限，已拒绝加载';
  if (code.includes('UNSUPPORTED_MEDIA_TYPE')) {
    return '远端返回的不是受支持的图片（可能是登录页或可执行内容）';
  }
  if (code.includes('DATA_SPACE_CHANGED')) return '数据空间已切换，请重试';
  if (code.includes('REMOTE_UNAVAILABLE')) return '暂时无法连接禅道，请稍后重试';
  return e?.message || '加载失败，请重试';
}

async function loadZentaoImage(att: TaskContentAttachment) {
  const id = task.value?.id;
  if (!id || zentaoImageUrls.value[att.id] || zentaoImageLoading.value[att.id]) return;
  const generation = imageGeneration;
  const seq = (imageRequestSeq[att.id] ?? 0) + 1;
  imageRequestSeq[att.id] = seq;
  zentaoImageLoading.value = { ...zentaoImageLoading.value, [att.id]: true };
  zentaoImageErrors.value = { ...zentaoImageErrors.value, [att.id]: '' };
  try {
    const image = await api.getTaskAttachment(id, att.id);
    if (generation !== imageGeneration || imageRequestSeq[att.id] !== seq || task.value?.id !== id) return;
    const url = base64ToBlobUrl(image.data_base64, image.mime);
    zentaoImageUrls.value = { ...zentaoImageUrls.value, [att.id]: url };
  } catch (e: any) {
    if (generation !== imageGeneration || imageRequestSeq[att.id] !== seq || task.value?.id !== id) return;
    zentaoImageErrors.value = {
      ...zentaoImageErrors.value,
      [att.id]: attachmentErrorMessage(e),
    };
  } finally {
    if (generation === imageGeneration && imageRequestSeq[att.id] === seq && task.value?.id === id) {
      zentaoImageLoading.value = { ...zentaoImageLoading.value, [att.id]: false };
    }
  }
}

async function loadContent(includeRaw = false) {
  const id = task.value?.id;
  const seq = ++loadSeq;
  if (!id) {
    contentView.value = null;
    contentError.value = null;
    contentLoading.value = false;
    return;
  }
  contentLoading.value = true;
  contentError.value = null;
  try {
    const view = await api.getTaskContent(id, includeRaw);
    // 竞态守卫：请求期间可能已切换任务或发起了更新的一次加载，
    // 迟到的旧响应必须直接丢弃，不能覆盖当前任务的正文/附件。
    if (seq !== loadSeq || task.value?.id !== id) return;
    contentView.value = view;
    // 已缓存的站内图片自动展示（本地读取，无网络）；未缓存的由用户点击按需拉取。
    for (const att of view.attachments) {
      if (att.source === 'zentao' && att.cache_state === 'cached') loadZentaoImage(att);
    }
    // 首次加载时决定默认模式：空正文的纯本地任务直接进入编辑。
    const fmt = view.content_format;
    const hasBody = !!(view.normalized_markdown || '').trim();
    if (!hasBody && !task.value?.remote && fmt !== 'html') {
      mode.value = 'edit';
    }
  } catch (e: any) {
    if (seq !== loadSeq || task.value?.id !== id) return;
    contentView.value = null;
    const detail = e?.message ? String(e.message) : '';
    contentError.value = detail ? `正文加载失败：${detail}` : '正文加载失败，请重试';
  } finally {
    // 只有最新请求才能关闭加载态；旧响应不能把新请求的 loading 提前清掉。
    if (seq === loadSeq && task.value?.id === id) contentLoading.value = false;
  }
}

/** 源格式是否需要后端归一化正文（html/unknown 绝不能用原始 description 兜底）。 */
function needsDerivedContent(format: string | null | undefined): boolean {
  return format === 'html' || format === 'unknown';
}

async function enterEdit() {
  // 加载在途时禁止切换编辑态，避免拿到不完整/过期的 contentView。
  if (contentLoading.value) return;
  const targetId = task.value?.id;
  if (!targetId) return;
  if (!contentView.value) await loadContent();
  // 等待期间任务可能已切换，不能把 A 的内容带进 B 的编辑器。
  if (task.value?.id !== targetId) return;

  const view = contentView.value;
  const format = view?.content_format ?? task.value?.content_format ?? 'unknown';
  // R2：html/unknown 源加载失败时绝不回退原始 HTML，保持阅读态并提示重试。
  if (needsDerivedContent(format) && (!view || view.task_id !== targetId)) {
    uiStore.showMessage('正文加载失败，暂时无法编辑，请重试', 'error');
    mode.value = 'read';
    return;
  }
  mode.value = 'edit';
}

async function enterRead() {
  saveDescription();
  mode.value = 'read';
  await loadContent();
}

async function toggleRaw() {
  if (!contentView.value?.raw_remote_html) {
    await loadContent(true);
  }
  showRaw.value = !showRaw.value;
}

async function adoptRemote() {
  const t = task.value;
  if (!t) return;
  const ok = await uiStore.confirm(
    '采用远端正文？',
    '将用禅道上的最新正文覆盖本地编辑；此操作会清除冲突标记，且不可撤销。'
  );
  if (!ok) return;
  try {
    await api.adoptRemoteContent(t.id, t.revision);
    uiStore.showMessage('已采用远端正文', 'success');
    showRaw.value = false;
    conflictDismissed.value = false;
    await taskStore.loadTasks();
    await loadFullTask();
    await loadContent();
    mode.value = 'read';
  } catch (e: any) {
    uiStore.showMessage(e.message || '采用远端正文失败', 'error');
  }
}

const attachments = computed<string[]>(() => {
  const raw = fullTask.value?.attachments ?? task.value?.attachments;
  if (!raw) return [];
  try {
    return JSON.parse(raw);
  } catch {
    return [];
  }
});

function saveDescription() {
  const t = task.value;
  if (!t || mode.value !== 'edit') return;
  const value = descBuffer.value;
  if ((value || null) === (t.description || null)) return;
  taskStore
    .updateDetails(t.id, { description: value || null, content_format: 'markdown' })
    .then(() => loadContent())
    .catch((e: any) => uiStore.showMessage(e.message || '保存描述失败', 'error'));
}

async function onPaste(e: ClipboardEvent) {
  const items = e.clipboardData?.items;
  if (!items || items.length === 0) return;

  const newImages: string[] = [];
  for (let i = 0; i < items.length; i++) {
    const item = items[i];
    if (item.type.startsWith('image/') || item.kind === 'file') {
      const file = item.getAsFile();
      if (file && file.type.startsWith('image/')) {
        const reader = new FileReader();
        const p = new Promise<string>((resolve) => {
          reader.onload = (ev) => resolve(ev.target?.result as string);
        });
        reader.readAsDataURL(file);
        newImages.push(await p);
      }
    }
  }

  if (newImages.length > 0) {
    e.preventDefault();
    const current = [...attachments.value, ...newImages];
    await taskStore.updateDetails(task.value!.id, { attachments: JSON.stringify(current) });
    await loadFullTask();
  }
}

async function onUploadImg(files: Array<File>) {
  const newImages: string[] = [];
  for (const file of files) {
    if (file.type.startsWith('image/')) {
      const reader = new FileReader();
      const p = new Promise<string>((resolve) => {
        reader.onload = (ev) => resolve(ev.target?.result as string);
      });
      reader.readAsDataURL(file);
      newImages.push(await p);
    }
  }
  if (newImages.length > 0 && task.value) {
    const current = [...attachments.value, ...newImages];
    await taskStore.updateDetails(task.value.id, { attachments: JSON.stringify(current) });
    await loadFullTask();
  }
}

async function removeImage(index: number) {
  if (!task.value) return;
  const current = [...attachments.value];
  current.splice(index, 1);
  await taskStore.updateDetails(task.value.id, { attachments: JSON.stringify(current) });
  await loadFullTask();
}

// ---------- 状态 / 优先级 / 项目 ----------

function setStatus(status: TaskStatus) {
  if (!task.value || task.value.status === status) return;
  taskStore.updateStatus(task.value.id, status);
}

function changePriority() {
  if (!task.value) return;
  taskStore.updatePriority(task.value.id, (task.value.priority + 1) % 4);
}

function changeProject(projectId: string) {
  if (!task.value || task.value.project_id === projectId) return;
  const proj = projectStore.projects.find(p => p.id === projectId);
  taskStore
    .moveTask(task.value.id, projectId)
    .then(() => uiStore.showMessage(`已移动到「${proj?.name || '项目'}」`, 'success'))
    .catch((e: any) => uiStore.showMessage(e.message || '移动任务失败', 'error'));
}

const priorityInfo = computed(() => {
  switch (task.value?.priority) {
    case 1: return { text: '低', color: 'text-blue-600 bg-blue-50 border-blue-100', iconColor: 'text-blue-500' };
    case 2: return { text: '中', color: 'text-amber-600 bg-amber-50 border-amber-100', iconColor: 'text-amber-500' };
    case 3: return { text: '高', color: 'text-rose-600 bg-rose-50 border-rose-100', iconColor: 'text-rose-500' };
    default: return { text: '无', color: 'text-slate-500 bg-slate-50 border-slate-200', iconColor: 'text-slate-400' };
  }
});

const taskProject = computed(() => projectStore.projects.find(p => p.id === task.value?.project_id));

// ---------- 时间 ----------

const showTimeModal = ref(false);

/** 保存时间规划（弹窗通过 save 事件把结果抛回来） */
function saveTime(input: TaskUpdateInput) {
  const t = task.value;
  if (!t) return;
  taskStore
    .updateDetails(t.id, input)
    .then(() => { showTimeModal.value = false; })
    .catch((e: any) => uiStore.showMessage(e.message || '保存失败', 'error'));
}

const formatDate = (iso: string) =>
  new Date(iso).toLocaleString('zh-CN', { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });

const durationText = computed(() => (task.value ? taskDurationText(task.value) : ''));

// ---------- 删除 ----------

async function removeTask() {
  const t = task.value;
  if (!t) return;
  const ok = await uiStore.confirm(
    '删除这个任务？',
    `「${t.title}」将被移入回收站，删除后 5 秒内可在列表底部撤销。`
  );
  if (!ok) return;
  // 先关抽屉再删：任务一旦被移出列表，抽屉内容会因 v-if 立刻消失，
  // 先关能走完退出动画，撤销提示也不会被抽屉盖住。
  close();
  taskStore.removeTask(t.id);
}

// ---------- 生命周期 ----------

/** Esc 关闭抽屉 */
function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') close();
}

function destroyVditor() {
  if (vditorInstance) {
    vditorInstance.destroy();
    vditorInstance = null;
  }
}

async function createVditor() {
  destroyVditor();
  await nextTick();
  if (!vditorContainer.value) return;
  // 编辑基准始终是 Markdown：HTML/unknown 源必须使用后端派生的 normalized_markdown，
  // 加载失败时绝不回退到原始 HTML 兜底。
  const targetId = task.value?.id;
  const view = contentView.value;
  const format = view?.content_format ?? task.value?.content_format ?? 'unknown';
  let source: string;
  if (needsDerivedContent(format)) {
    if (!view || view.task_id !== targetId || typeof view.normalized_markdown !== 'string') {
      uiStore.showMessage('正文加载失败，暂时无法编辑，请重试', 'error');
      mode.value = 'read';
      return;
    }
    source = view.normalized_markdown;
  } else {
    source = task.value?.description || '';
  }
  descBuffer.value = source;
  vditorInstance = new Vditor(vditorContainer.value, {
    mode: 'ir',
    value: source,
    cache: { enable: false },
    outline: { enable: false, position: 'left' },
    toolbar: ['bold', 'italic', 'strike', '|', 'list', 'ordered-list', 'check', '|', 'quote', 'code', 'link', '|', 'undo', 'redo'],
    height: 'auto',
    minHeight: 140,
    input(value) {
      descBuffer.value = value;
    },
    blur() {
      saveDescription();
    },
    upload: {
      handler(files) {
        onUploadImg(files);
        return null;
      },
    },
  });
}

// 阅读/编辑切换：只有编辑态才创建 Vditor，避免把 HTML 灌进编辑器。
watch(mode, (m) => {
  if (m === 'edit') nextTick(createVditor);
  else destroyVditor();
});

function onDataVersion() {
  loadFullTask();
}

onMounted(async () => {
  window.addEventListener('keydown', onKeydown);
  window.addEventListener('wm:data-version', onDataVersion);
  await integrationStore.loadConfig().catch(() => {});
  await integrationStore.loadOperations().catch(() => {});
  if (!bindSiteId.value) bindSiteId.value = integrationStore.defaultSite?.id || '';
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown);
  window.removeEventListener('wm:data-version', onDataVersion);
  // 卸载前把还没落库的描述存下来
  saveDescription();
  destroyVditor();
  resetZentaoImages();
});
</script>

<template>
  <Teleport to="body">
    <Transition name="drawer">
      <div v-if="task" class="fixed inset-0 z-[85] flex justify-end" data-no-collapse>
        <!-- 遮罩：点一下关闭抽屉 -->
        <div class="absolute inset-0 bg-slate-900/20" @click="close"></div>

        <!-- 抽屉面板 -->
        <div
          class="drawer-panel relative h-full w-[540px] max-w-[88vw] bg-white shadow-2xl border-l border-slate-100 flex flex-col"
          @click.stop
        >
          <!-- 顶部栏 -->
          <div class="flex items-center gap-2 px-5 py-3 border-b border-slate-100 flex-shrink-0">
            <span
              v-if="taskProject"
              class="flex items-center gap-1.5 px-2 py-1 rounded-lg bg-slate-50 border border-slate-100 text-[12px] text-slate-600"
            >
              <span class="w-1.5 h-1.5 rounded-full" :style="{ backgroundColor: taskProject.color }"></span>
              {{ taskProject.name }}
            </span>
            <span
              class="flex items-center gap-1 px-2 py-1 rounded-lg border text-[12px] font-medium"
              :class="priorityInfo.color"
            >
              <Flag class="w-3 h-3" :class="priorityInfo.iconColor" />
              {{ priorityInfo.text }}
            </span>

            <div class="flex-1"></div>

            <button
              @click="close"
              class="p-1.5 rounded-lg text-slate-400 hover:text-slate-700 hover:bg-slate-100 transition-colors"
              title="关闭 (Esc)"
            >
              <X class="w-4 h-4" />
            </button>
          </div>

          <!-- 主体 -->
          <div class="flex-1 min-h-0 overflow-y-auto custom-scrollbar px-5 py-4 space-y-5">
            <!-- 标题 -->
            <input
              v-model="editTitle"
              @change="saveTitle"
              @keydown.enter="($event.target as HTMLInputElement).blur()"
              type="text"
              placeholder="任务标题"
              class="w-full bg-transparent border-0 px-0 py-0 text-[17px] font-semibold text-slate-800 placeholder:text-slate-300 focus:outline-none focus:ring-0"
            />

            <!-- 状态 -->
            <div class="flex items-center gap-2">
              <span class="text-[12px] font-medium text-slate-400 w-10 flex-shrink-0">状态</span>
              <div class="flex items-center gap-1 bg-slate-100 rounded-xl p-1">
                <button
                  v-for="opt in ([
                    { key: 'todo', label: '未开始', icon: Circle },
                    { key: 'in_progress', label: '进行中', icon: PlayCircle },
                    { key: 'completed', label: '已完成', icon: CheckCircle2 },
                  ] as const)"
                  :key="opt.key"
                  @click="setStatus(opt.key)"
                  :class="[
                    'flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-[12px] font-medium transition-all duration-200',
                    task.status === opt.key
                      ? 'bg-white text-slate-800 shadow-sm'
                      : 'text-slate-500 hover:text-slate-700',
                  ]"
                >
                  <component
                    :is="opt.icon"
                    class="w-3.5 h-3.5"
                    :class="{
                      'text-slate-300': task.status !== opt.key && opt.key === 'todo',
                      'text-blue-500': opt.key === 'in_progress' && task.status === 'in_progress',
                      'text-emerald-500': opt.key === 'completed' && task.status === 'completed',
                      'text-slate-400': task.status !== opt.key && opt.key !== 'todo',
                    }"
                  />
                  <span>{{ opt.label }}</span>
                </button>
              </div>
            </div>

            <!-- 时间信息 -->
            <div class="flex items-center gap-2">
              <span class="text-[12px] font-medium text-slate-400 w-10 flex-shrink-0">时间</span>
              <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-slate-500">
                <span v-if="task.due_date" class="flex items-center gap-1" title="任务时间（预定）">
                  <Calendar class="w-3 h-3" />
                  <span>{{ formatDate(task.due_date) }}</span>
                </span>
                <span v-if="task.started_at" class="flex items-center gap-1" title="实际开始时间">
                  <PlayCircle class="w-3 h-3" />
                  <span>{{ formatDate(task.started_at) }}</span>
                </span>
                <span v-if="task.completed_at" class="flex items-center gap-1 text-emerald-600" title="实际完成时间">
                  <CheckCircle2 class="w-3 h-3" />
                  <span>{{ formatDate(task.completed_at) }}</span>
                </span>
                <span v-if="durationText" class="flex items-center gap-1" title="已耗时">
                  <Clock class="w-3 h-3" />
                  <span>{{ durationText }}</span>
                </span>
                <span v-if="!task.due_date && !task.started_at && !task.completed_at" class="text-slate-300">
                  尚未记录时间
                </span>
              </div>
            </div>

            <!-- Agent / 负责人 / 阶段 / 进度 -->
            <div class="rounded-xl border border-slate-100 bg-slate-50/60 px-3 py-2.5 space-y-2">
              <div class="flex items-center gap-2 flex-wrap text-[12px]">
                <Bot class="w-3.5 h-3.5 text-blue-500" />
                <span class="text-slate-500">负责人</span>
                <span class="px-2 py-0.5 rounded-md bg-white border border-slate-200 font-medium text-slate-700">
                  {{ task.assignee || 'me' }}
                </span>
                <span v-if="task.stage" class="px-2 py-0.5 rounded-md bg-indigo-50 text-indigo-600 font-medium">
                  {{ stageLabel(task.stage) }}
                </span>
                <span v-if="task.external_ref" class="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-white border border-slate-200 text-slate-500 text-[11px]">
                  <Tag class="w-3 h-3" />
                  {{ task.external_ref }}
                </span>
                <span class="ml-auto text-[11px] font-medium text-slate-600">{{ task.progress ?? 0 }}%</span>
              </div>
              <div class="w-full h-1.5 bg-slate-200 rounded-full overflow-hidden">
                <div
                  class="h-full rounded-full transition-all duration-300"
                  :class="task.stage === 'waiting_owner' ? 'bg-amber-500' : 'bg-blue-500'"
                  :style="{ width: `${task.progress ?? 0}%` }"
                ></div>
              </div>
            </div>

            <!-- 禅道远端关联 -->
            <div class="rounded-xl border border-slate-100 bg-slate-50/60 px-3 py-2.5 space-y-1.5">
              <div class="flex items-center gap-2">
                <Link2 class="w-3.5 h-3.5 text-indigo-500" />
                <span class="text-[12px] font-medium text-slate-600">禅道</span>
                <div class="flex-1"></div>
                <template v-if="task.remote">
                  <span
                    class="text-[11px] px-1.5 py-0.5 rounded-md bg-indigo-600 text-white font-medium"
                    :title="`来源：${sourceLabel}（${task.remote.site_name} #${task.remote.remote_id}）`"
                  >
                    {{ sourceLabel }}
                  </span>
                  <span
                    class="text-[11px] px-1.5 py-0.5 rounded-md bg-indigo-50 border border-indigo-100 text-indigo-600 max-w-[10rem] truncate inline-block align-middle"
                    :title="`${task.remote.site_name} #${task.remote.remote_id}`"
                  >
                    {{ task.remote.site_name }} #{{ task.remote.remote_id }}
                  </span>
                  <span class="text-[11px] text-slate-500">{{ remoteStateLabel }}</span>
                </template>
                <span v-else class="text-[11px] text-slate-400">未关联</span>
              </div>
              <template v-if="task.remote">
                <div class="flex items-center gap-3 text-[11px] text-slate-400">
                  <span v-if="task.remote.raw_status">原始状态：{{ task.remote.raw_status }}</span>
                  <span v-if="task.remote.last_synced_at">同步于 {{ formatDate(task.remote.last_synced_at) }}</span>
                </div>
                <a
                  v-if="task.remote.web_url"
                  :href="task.remote.web_url"
                  target="_blank"
                  rel="noreferrer"
                  @click.prevent="openRemote(task.remote.web_url)"
                  class="inline-flex items-center gap-1 text-[12px] text-indigo-600 hover:text-indigo-700"
                  title="在浏览器打开禅道任务"
                >
                  <ExternalLink class="w-3 h-3" />
                  <span>打开禅道任务</span>
                </a>
              </template>
              <div v-else class="flex items-center gap-2">
                <button
                  @click="showPublish = true"
                  class="flex items-center gap-1 px-2 py-1 rounded-lg text-[11px] text-white bg-indigo-600 hover:bg-indigo-700"
                >
                  <CloudUpload class="w-3 h-3" />
                  <span>发布到禅道</span>
                </button>
                <button
                  @click="showBind = true; bindSiteId = integrationStore.defaultSite?.id || ''"
                  class="flex items-center gap-1 px-2 py-1 rounded-lg text-[11px] text-slate-600 bg-white border border-slate-200 hover:bg-slate-100"
                >
                  <Search class="w-3 h-3" />
                  <span>绑定已有</span>
                </button>
              </div>

              <!-- 绑定已有远端任务 -->
              <div v-if="showBind" class="pt-1.5 space-y-1.5 border-t border-slate-200/60">
                <div class="flex items-center gap-1.5">
                  <select v-model="bindSiteId" class="flex-1 bg-white border border-slate-200 rounded-md px-2 py-1 text-[11px]">
                    <option value="">选择站点</option>
                    <option v-for="s in integrationStore.sites" :key="s.id" :value="s.id">{{ s.name }}</option>
                  </select>
                  <input
                    v-model="bindRemoteId"
                    placeholder="远端任务编号"
                    class="w-28 bg-white border border-slate-200 rounded-md px-2 py-1 text-[11px]"
                  />
                  <button
                    @click="bindExisting"
                    :disabled="binding"
                    class="px-2 py-1 rounded-md text-[11px] text-white bg-slate-700 hover:bg-slate-800 disabled:opacity-50"
                  >{{ binding ? '绑定中…' : '绑定' }}</button>
                  <button @click="showBind = false" class="px-2 py-1 rounded-md text-[11px] text-slate-500 hover:bg-slate-100">取消</button>
                </div>
                <p class="text-[10px] text-slate-400">先 GET 核验远端任务存在才绑定；不会创建新任务，也不会按标题猜测。</p>
              </div>
            </div>

            <!-- 个人备注（与远端正文分开） -->
            <div>
              <div class="flex items-center gap-2 mb-1.5">
                <StickyNote class="w-3.5 h-3.5 text-amber-500" />
                <span class="text-[12px] font-medium text-slate-400">个人备注</span>
                <span class="text-[11px] text-slate-300">只保存在本地，不会同步到禅道正文</span>
              </div>
              <textarea
                v-model="noteBuffer"
                @blur="savePersonalNote"
                rows="3"
                placeholder="记录只有自己需要的信息…"
                class="w-full bg-amber-50/40 border border-amber-100 rounded-lg px-3 py-2 text-[12px] text-slate-700 placeholder:text-slate-300 outline-none focus:ring-2 focus:ring-amber-200 resize-y"
              ></textarea>
            </div>

            <!-- 描述：阅读 / 编辑双模式 -->
            <div>
              <div class="flex items-center gap-2 mb-1.5">
                <span class="text-[12px] font-medium text-slate-400">描述</span>
                <span v-if="mode === 'read'" class="text-[11px] text-slate-300">
                  {{ contentView?.derived_from_html ? '已由 HTML 归一为 Markdown' : 'Markdown' }}
                </span>
                <span v-else class="text-[11px] text-slate-300">支持 Ctrl+V 粘贴图片</span>
                <div class="flex-1"></div>
                <button
                  v-if="mode === 'read'"
                  @click="enterEdit"
                  :disabled="contentLoading"
                  class="flex items-center gap-1 px-2 py-1 rounded-md text-[11px] text-slate-600 bg-slate-50 hover:bg-slate-100 border border-slate-200 disabled:opacity-40 disabled:cursor-not-allowed disabled:hover:bg-slate-50"
                  :title="contentLoading ? '正文加载中…' : '编辑正文（HTML 源会先转为 Markdown）'"
                >
                  <Pencil class="w-3 h-3" />
                  <span>编辑</span>
                </button>
                <button
                  v-else
                  @click="enterRead"
                  class="flex items-center gap-1 px-2 py-1 rounded-md text-[11px] text-white bg-indigo-600 hover:bg-indigo-700"
                >
                  <BookOpen class="w-3 h-3" />
                  <span>完成</span>
                </button>
              </div>

              <template v-if="mode === 'read'">
                <div v-if="contentLoading" class="text-[12px] text-slate-400 py-2">加载正文…</div>
                <div
                  v-else-if="contentError"
                  class="flex items-center gap-2 rounded-lg border border-rose-100 bg-rose-50 px-3 py-2 text-[12px] text-rose-600"
                >
                  <span class="flex-1">{{ contentError }}</span>
                  <button
                    @click="loadContent()"
                    class="px-2 py-1 rounded-md text-[11px] text-white bg-rose-600 hover:bg-rose-700"
                  >重试</button>
                </div>
                <div
                  v-else-if="readHtml"
                  class="prose prose-sm prose-slate max-w-none safe-content text-[13px]"
                  v-html="readHtml"
                ></div>
                <p v-else class="text-[12px] text-slate-300 py-1">暂无正文</p>

                <!-- 远端正文冲突：绝不静默覆盖本地编辑 -->
                <div
                  v-if="contentView?.remote_desc_conflict && !conflictDismissed"
                  class="mt-2 rounded-lg border border-amber-200 bg-amber-50 px-3 py-2 text-[11px] text-amber-700"
                >
                  <div class="font-medium">远端正文有更新，但本地也已编辑，本地内容已保留、未被覆盖。</div>
                  <div class="mt-1.5 flex flex-wrap items-center gap-2">
                    <button
                      @click="adoptRemote"
                      class="px-2 py-1 rounded-md text-[11px] text-white bg-amber-600 hover:bg-amber-700"
                    >采用远端正文</button>
                    <button
                      @click="toggleRaw"
                      class="px-2 py-1 rounded-md text-[11px] text-amber-700 bg-white border border-amber-200 hover:bg-amber-100"
                    >查看远端原文</button>
                    <button
                      @click="conflictDismissed = true"
                      class="px-2 py-1 rounded-md text-[11px] text-slate-500 hover:bg-amber-100"
                      title="仅收起本次提示；冲突状态保留，下次打开仍可查看远端原文或采用"
                    >暂不处理</button>
                  </div>
                </div>

                <!-- 远端保真原文（默认折叠，纯文本显示，不执行） -->
                <div v-if="contentView?.raw_available" class="mt-2">
                  <button
                    @click="toggleRaw"
                    class="inline-flex items-center gap-1 text-[11px] text-indigo-600 hover:text-indigo-700"
                  >
                    <ExternalLink class="w-3 h-3" />
                    <span>{{ showRaw ? '收起远端原文' : '查看远端原文（HTML）' }}</span>
                  </button>
                  <pre
                    v-if="showRaw && contentView?.raw_remote_html"
                    class="mt-1 max-h-60 overflow-auto rounded-lg bg-slate-50 border border-slate-100 p-2 text-[11px] text-slate-600 whitespace-pre-wrap break-all"
                  >{{ contentView.raw_remote_html }}</pre>
                </div>

                <!-- 禅道站内图片：受控按需读取，不直接 <img src="远端 URL"> -->
                <div v-if="zentaoAttachments.length" class="mt-3 space-y-1.5">
                  <div class="text-[11px] text-slate-400">禅道图片附件（{{ zentaoAttachments.length }}）</div>
                  <div
                    v-for="att in zentaoAttachments"
                    :key="att.id"
                    class="rounded-lg border border-slate-100 bg-slate-50/70 overflow-hidden"
                  >
                    <div class="flex items-center gap-2 px-2.5 py-2">
                      <ImageIcon class="w-3.5 h-3.5 text-slate-400 flex-shrink-0" />
                      <div class="min-w-0 flex-1">
                        <div class="text-[12px] text-slate-700 truncate">
                          {{ att.filename || ('附件 #' + (att.file_id || att.id)) }}
                        </div>
                        <div class="text-[10px] text-slate-400">
                          fileID {{ att.file_id || '未知' }} ·
                          {{ att.cache_state === 'cached' ? '已缓存' : '可按需读取（需已登录禅道）' }}
                        </div>
                      </div>
                      <div class="flex items-center gap-1 flex-shrink-0">
                        <button
                          v-if="!zentaoImageUrls[att.id] && !zentaoImageLoading[att.id]"
                          @click="loadZentaoImage(att)"
                          :disabled="!att.can_fetch"
                          class="flex items-center gap-1 px-2 py-1 rounded-md text-[11px] text-white bg-indigo-600 hover:bg-indigo-700 disabled:opacity-50 disabled:cursor-not-allowed"
                          title="通过应用受控通道读取（不直接访问远端 URL）"
                        >
                          <ImageIcon class="w-3 h-3" />
                          <span>{{ att.cache_state === 'cached' ? '显示图片' : '加载图片' }}</span>
                        </button>
                        <button
                          v-if="att.remote_url"
                          @click="openRemote(att.remote_url)"
                          class="flex items-center gap-1 px-2 py-1 rounded-md text-[11px] text-indigo-600 bg-white border border-indigo-100 hover:bg-indigo-50"
                          title="在系统浏览器中打开（需已登录禅道）"
                        >
                          <ExternalLink class="w-3 h-3" />
                          <span>在浏览器打开</span>
                        </button>
                      </div>
                    </div>
                    <div v-if="zentaoImageLoading[att.id]" class="px-2.5 pb-2 text-[11px] text-slate-400">
                      正在读取图片…
                    </div>
                    <div v-else-if="zentaoImageErrors[att.id]" class="px-2.5 pb-2 text-[11px] text-rose-600">
                      {{ zentaoImageErrors[att.id] }}
                      <button @click="loadZentaoImage(att)" class="ml-1 underline hover:text-rose-700">重试</button>
                    </div>
                    <div v-else-if="zentaoImageUrls[att.id]" class="px-2.5 pb-2">
                      <img
                        :src="zentaoImageUrls[att.id]"
                        :alt="att.filename || ('附件 #' + (att.file_id || att.id))"
                        loading="lazy"
                        class="max-h-72 w-auto rounded-md border border-slate-200 bg-white"
                      />
                      <div class="text-[10px] text-slate-400 mt-1">
                        {{ att.mime || '图片' }} · {{ att.cached_size_bytes || att.size_bytes || '—' }} 字节 · 受控读取
                      </div>
                    </div>
                  </div>
                </div>

                <!-- 外站图片：只给安全链接 -->
                <div v-if="externalAttachments.length" class="mt-2 flex flex-wrap gap-1.5">
                  <button
                    v-for="att in externalAttachments"
                    :key="att.id"
                    @click="openRemote(att.remote_url)"
                    class="inline-flex items-center gap-1 px-2 py-1 rounded-md text-[11px] text-slate-500 bg-slate-50 border border-slate-200 hover:bg-slate-100"
                  >
                    <ExternalLink class="w-3 h-3" />
                    <span>外站图片</span>
                  </button>
                </div>
              </template>

              <template v-else>
                <div
                  ref="vditorContainer"
                  class="!border-slate-200 !rounded-lg !shadow-sm !bg-slate-50 min-h-[140px]"
                  @paste="onPaste"
                ></div>
              </template>
            </div>

            <!-- 附件 -->
            <div v-if="attachments.length > 0" class="flex flex-wrap gap-2">
              <div v-for="(img, idx) in attachments" :key="idx" class="relative group/img">
                <img
                  @click="uiStore.openPreview(attachments, idx)"
                  :src="img"
                  class="h-16 w-16 object-cover rounded-md border border-slate-200 shadow-sm cursor-pointer hover:opacity-90 transition-opacity"
                  title="点击放大预览"
                />
                <button
                  @click="removeImage(idx)"
                  class="absolute -top-1.5 -right-1.5 bg-rose-500 text-white rounded-full p-0.5 opacity-0 group-hover/img:opacity-100 transition-opacity z-10"
                  title="删除图片"
                >
                  <X class="w-3 h-3" />
                </button>
              </div>
            </div>

            <!-- 子任务 -->
            <SubtaskSection :parent-id="task.id" />

            <!-- 活动时间线 -->
            <div class="space-y-2 pt-1">
              <div class="flex items-center gap-1.5 text-[12px] font-semibold text-slate-600">
                <Activity class="w-3.5 h-3.5 text-slate-400" />
                <span>活动时间线 ({{ activities.length }})</span>
              </div>
              <div v-if="activities.length === 0" class="text-xs text-slate-400">
                暂无 Bot 或操作活动记录
              </div>
              <div v-else class="space-y-2.5 pl-2 border-l-2 border-slate-100">
                <div v-for="act in activities" :key="act.id" class="relative pl-3 text-xs">
                  <div class="flex items-center justify-between gap-2 text-[11px] text-slate-400">
                    <div class="flex items-center gap-1.5">
                      <span class="px-1.5 py-0.5 rounded bg-slate-100 text-slate-600 font-medium">
                        {{ activityKindLabel(act.kind) }}
                      </span>
                      <span class="font-medium text-slate-700">{{ act.actor }}</span>
                      <span v-if="act.progress !== null" class="text-blue-600">{{ act.progress }}%</span>
                    </div>
                    <span>{{ formatDate(act.created_at) }}</span>
                  </div>
                  <p v-if="act.message" class="text-slate-700 mt-0.5 whitespace-pre-wrap">{{ act.message }}</p>
                </div>
              </div>
            </div>
          </div>

          <!-- 底部操作 -->
          <div class="px-5 py-3 border-t border-slate-100 flex items-center gap-2 flex-shrink-0">
            <button
              @click="showTimeModal = true"
              class="flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[12px] text-slate-600 bg-slate-50 hover:bg-slate-100 border border-slate-200 transition-colors"
            >
              <Calendar class="w-3.5 h-3.5" />
              <span>时间规划</span>
            </button>

            <button
              @click="changePriority"
              :class="['flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[12px] font-medium border transition-colors', priorityInfo.color]"
              title="切换优先级"
            >
              <Flag class="w-3.5 h-3.5" :class="priorityInfo.iconColor" />
              <span>优先级</span>
            </button>

            <div class="relative flex items-center">
              <FolderInput class="w-3.5 h-3.5 absolute left-2.5 text-slate-400 pointer-events-none" />
              <select
                :value="task.project_id"
                @change="changeProject(($event.target as HTMLSelectElement).value)"
                class="pl-8 pr-2.5 py-1.5 rounded-lg text-[12px] text-slate-600 bg-slate-50 hover:bg-slate-100 border border-slate-200 outline-none focus:ring-2 focus:ring-blue-200 transition-colors"
                title="移动到项目"
              >
                <option v-for="proj in projectStore.activeProjects" :key="proj.id" :value="proj.id">
                  {{ proj.is_default ? '收件箱' : proj.name }}
                </option>
              </select>
            </div>

            <div class="flex-1"></div>

            <button
              @click="removeTask"
              class="flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[12px] text-rose-600 bg-rose-50 hover:bg-rose-100 transition-colors"
            >
              <Trash2 class="w-3.5 h-3.5" />
              <span>删除</span>
            </button>
          </div>

          <!-- 时间规划弹窗 -->
          <TaskTimeModal
            v-if="showTimeModal"
            :task="task"
            @close="showTimeModal = false"
            @save="saveTime"
          />

          <!-- 发布到禅道 -->
          <PublishTaskDialog
            v-if="showPublish"
            :task="task"
            @close="showPublish = false"
            @published="onPublished"
          />
        </div>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
/* 抽屉滑入 */
.drawer-enter-active,
.drawer-leave-active {
  transition: opacity 0.25s ease;
}
.drawer-enter-active .drawer-panel,
.drawer-leave-active .drawer-panel {
  transition: transform 0.3s cubic-bezier(0.32, 0.72, 0, 1);
}
.drawer-enter-from,
.drawer-leave-to {
  opacity: 0;
}
.drawer-enter-from .drawer-panel,
.drawer-leave-to .drawer-panel {
  transform: translateX(100%);
}

.custom-scrollbar::-webkit-scrollbar {
  width: 4px;
}
.custom-scrollbar::-webkit-scrollbar-track {
  background: transparent;
}
.custom-scrollbar::-webkit-scrollbar-thumb {
  background-color: transparent;
  border-radius: 4px;
}
.custom-scrollbar:hover::-webkit-scrollbar-thumb {
  background-color: #cbd5e1;
}
</style>
