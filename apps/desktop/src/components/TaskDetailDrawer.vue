<script setup lang="ts">
import { ref, computed, watch, nextTick, onMounted, onBeforeUnmount } from 'vue';
import type { Task, TaskStatus, TaskUpdateInput } from '../types/task';
import { useTaskStore } from '../stores/taskStore';
import { useUiStore } from '../stores/uiStore';
import { useProjectStore } from '../stores/projectStore';
import { taskDurationText } from '../lib/duration';
import SubtaskSection from './SubtaskSection.vue';
import TaskTimeModal from './TaskTimeModal.vue';
import {
  Circle, PlayCircle, CheckCircle2, X, Calendar, Flag, Trash2, Clock, FolderInput,
} from 'lucide-vue-next';
import Vditor from 'vditor';
import 'vditor/dist/index.css';

const props = defineProps<{ taskId: string | null }>();
const emit = defineEmits<{ close: [] }>();

const taskStore = useTaskStore();
const uiStore = useUiStore();
const projectStore = useProjectStore();

/** 抽屉里展示的任务；任务被删掉后自动关闭抽屉 */
const task = computed<Task | null>(() => {
  if (!props.taskId) return null;
  return taskStore.tasks.find(t => t.id === props.taskId) ?? null;
});

watch(
  () => props.taskId,
  (id) => {
    if (id && !taskStore.tasks.some(t => t.id === id)) {
      // 任务已不在列表里（例如被删除），直接关掉抽屉
      emit('close');
    }
  }
);

const close = () => emit('close');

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

const attachments = computed<string[]>(() => {
  if (!task.value?.attachments) return [];
  try {
    return JSON.parse(task.value.attachments);
  } catch {
    return [];
  }
});

function saveDescription() {
  const t = task.value;
  if (!t) return;
  const value = descBuffer.value;
  if ((value || null) === (t.description || null)) return;
  taskStore
    .updateDetails(t.id, { description: value || null })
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
  }
}

async function removeImage(index: number) {
  if (!task.value) return;
  const current = [...attachments.value];
  current.splice(index, 1);
  await taskStore.updateDetails(task.value.id, { attachments: JSON.stringify(current) });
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
  descBuffer.value = task.value?.description || '';
  vditorInstance = new Vditor(vditorContainer.value, {
    mode: 'ir',
    value: descBuffer.value,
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

// 抽屉里换了另一个任务时，编辑器要跟着重建（否则显示的还是上一个任务的描述）
watch(
  () => task.value?.id,
  (id, oldId) => {
    if (id && id !== oldId) createVditor();
  }
);

onMounted(async () => {
  window.addEventListener('keydown', onKeydown);
  await createVditor();
});

onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKeydown);
  // 卸载前把还没落库的描述存下来
  saveDescription();
  destroyVditor();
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

            <!-- 描述 -->
            <div>
              <div class="flex items-center gap-2 mb-1.5">
                <span class="text-[12px] font-medium text-slate-400">描述</span>
                <span class="text-[11px] text-slate-300">支持 Ctrl+V 粘贴图片</span>
              </div>
              <div
                ref="vditorContainer"
                class="!border-slate-200 !rounded-lg !shadow-sm !bg-slate-50 min-h-[140px]"
                @paste="onPaste"
              ></div>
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
