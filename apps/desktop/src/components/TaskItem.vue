<script setup lang="ts">
import { ref, computed } from 'vue';
import type { Task, TaskStatus } from '../types/task';
import { useTaskStore } from '../stores/taskStore';
import { useSubtaskStore } from '../stores/subtaskStore';
import { useUiStore } from '../stores/uiStore';
import { useProjectStore } from '../stores/projectStore';
import { Circle, CheckCircle2, PlayCircle, Trash2, Flag, X, Clock, Calendar, Check, ChevronRight, ListChecks, Link2 } from 'lucide-vue-next';
import { taskDurationText } from '../lib/duration';
import { remoteSourceLabel } from '../lib/remoteSource';
import { marked } from 'marked';

const props = defineProps<{ task: Task }>();
const taskStore = useTaskStore();
const subtaskStore = useSubtaskStore();
const uiStore = useUiStore();
const projectStore = useProjectStore();

/** 本任务的子任务（子任务不联动主任务状态，只作展示与提醒） */
const mySubtasks = computed(() => subtaskStore.of(props.task.id));
const subtaskDone = computed(() => mySubtasks.value.filter(t => t.status === 'completed').length);
const allSubtasksDone = computed(
  () => mySubtasks.value.length > 0 && subtaskDone.value === mySubtasks.value.length
);

const attachments = computed<string[]>(() => {
  if (!props.task.attachments) return [];
  try {
    return JSON.parse(props.task.attachments);
  } catch {
    return [];
  }
});

const renderedMarkdown = computed(() => {
  if (!props.task.description) return '';
  return marked.parse(props.task.description, { gfm: true, breaks: true }) as string;
});

const formatDate = (iso: string) => {
  return new Date(iso).toLocaleString('zh-CN', {
    month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit'
  });
};

/** 卡片元数据行展示的耗时，优先用时间戳现算、精确到秒 */
const durationText = computed(() => taskDurationText(props.task));

const toggleStatus = () => {
  let next: TaskStatus = 'todo';
  if (props.task.status === 'todo') next = 'in_progress';
  else if (props.task.status === 'in_progress') next = 'completed';
  else next = 'todo';
  taskStore.updateStatus(props.task.id, next);
};

/** 点击卡片 → 右侧抽屉打开任务详情 */
const openDrawer = () => {
  taskStore.openTask(props.task.id);
};

// ---------- 图片附件（Ctrl+V 粘贴） ----------

const onPaste = async (e: ClipboardEvent) => {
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
    await taskStore.updateDetails(props.task.id, { attachments: JSON.stringify(current) });
  }
};

const removeImage = async (index: number) => {
  const current = [...attachments.value];
  current.splice(index, 1);
  await taskStore.updateDetails(props.task.id, { attachments: JSON.stringify(current) });
};

const priorityInfo = computed(() => {
  switch(props.task.priority) {
    case 1: return { text: '低', color: 'text-blue-600 bg-blue-50 border-blue-100', iconColor: 'text-blue-500' };
    case 2: return { text: '中', color: 'text-amber-600 bg-amber-50 border-amber-100', iconColor: 'text-amber-500' };
    case 3: return { text: '高', color: 'text-rose-600 bg-rose-50 border-rose-100', iconColor: 'text-rose-500' };
    default: return { text: '无', color: 'text-slate-500 bg-slate-50 border-slate-200', iconColor: 'text-slate-400' };
  }
});

const cardBorderClass = computed(() => {
  switch(props.task.priority) {
    case 1: return 'border-blue-200 hover:border-blue-400';
    case 2: return 'border-amber-300 hover:border-amber-500';
    case 3: return 'border-rose-400 hover:border-rose-600';
    default: return 'border-slate-100 hover:border-slate-300';
  }
});

const taskProject = computed(() => projectStore.projects.find(p => p.id === props.task.project_id));
const showProjectBadge = computed(() => (projectStore.currentViewId === 'inbox' || projectStore.currentViewId === 'completed') && !!taskProject.value);

/** 远端原始状态 → 中文徽标；保留原始值，不把取消/暂停混成完成 */
const remoteStateLabel = computed(() => {
  if (props.task.remote?.availability === 'inaccessible') return '不可访问';
  const state = props.task.remote?.remote_state;
  switch (state) {
    case 'todo': return '未开始';
    case 'in_progress': return '进行中';
    case 'paused': return '已暂停';
    case 'completed': return '已完成';
    case 'closed_done': return '已关闭·完成';
    case 'cancelled': return '已取消';
    case 'closed_cancel': return '已关闭·取消';
    default: return props.task.remote?.raw_status || '状态未知';
  }
});

/** 来源标签（禅道同步/禅道关联/本地发布/手动绑定），取真实关联元数据，
 *  与远端可达性分开：远端不可访问时来源标签依然显示 */
const sourceLabel = computed(() =>
  props.task.remote ? remoteSourceLabel(props.task.remote) : ''
);

const changePriority = () => {
  const next = (props.task.priority + 1) % 4;
  taskStore.updatePriority(props.task.id, next);
};

const del = () => {
  taskStore.removeTask(props.task.id);
};

// Context Menu —— 一级只放「标记优先级 / 设置项目」入口，具体选项收进二级菜单
const MENU_WIDTH = 176;     // 一级菜单宽度 (w-44)
const SUBMENU_WIDTH = 176;  // 二级菜单宽度 (w-44)
const MENU_HEIGHT = 150;    // 一级菜单大致高度（3 行），用于避免超出视口底部

const contextMenu = ref({
  show: false,
  x: 0,
  y: 0,
  /** 右侧空间不足时，二级菜单改为向左展开 */
  submenuLeft: false,
  /** 菜单靠近视口下半部时，二级菜单改为向上对齐展开 */
  submenuBottom: false,
});

/** 当前展开的二级菜单 */
const openSub = ref<'priority' | 'project' | null>(null);

const priorityOptions = [
  { value: 0, text: '无优先级', iconColor: 'text-slate-400' },
  { value: 1, text: '低优先级', iconColor: 'text-blue-500' },
  { value: 2, text: '中优先级', iconColor: 'text-amber-500' },
  { value: 3, text: '高优先级', iconColor: 'text-rose-500' },
];

/** 二级菜单相对一级项的定位（左右翻转按可用空间决定） */
const submenuAnchorClass = computed(() =>
  contextMenu.value.submenuLeft ? 'right-full pr-1' : 'left-full pl-1'
);
const submenuAnchorStyle = computed(() =>
  contextMenu.value.submenuBottom ? { bottom: '0px', top: 'auto' } : { top: '0px' }
);

const onContextMenu = (e: MouseEvent) => {
  const x = Math.max(8, Math.min(e.clientX, window.innerWidth - MENU_WIDTH - 8));
  const y = Math.max(8, Math.min(e.clientY, window.innerHeight - MENU_HEIGHT - 8));
  contextMenu.value = {
    show: true,
    x,
    y,
    submenuLeft: x + MENU_WIDTH + SUBMENU_WIDTH + 8 > window.innerWidth,
    submenuBottom: y > window.innerHeight / 2,
  };
  openSub.value = null;
};

const closeContextMenu = () => {
  contextMenu.value.show = false;
  openSub.value = null;
};

/** 点击一级项切换二级菜单（悬停展开由模板中的 @mouseenter 负责） */
const toggleSub = (key: 'priority' | 'project') => {
  openSub.value = openSub.value === key ? null : key;
};

const setPriority = (p: number) => {
  closeContextMenu();
  if (p !== props.task.priority) taskStore.updatePriority(props.task.id, p);
};

const moveToProject = async (projectId: string) => {
  closeContextMenu();
  if (projectId === props.task.project_id) return;
  try {
    await taskStore.moveTask(props.task.id, projectId);
    const proj = projectStore.projects.find(p => p.id === projectId);
    uiStore.showMessage(`已移动到「${proj?.name || '项目'}」`, 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '移动任务失败', 'error');
  }
};

const deleteFromMenu = () => {
  closeContextMenu();
  del();
};

</script>

<template>
  <div
    class="group relative flex flex-col px-4 py-3 mx-6 mb-3 bg-white rounded-xl border shadow-[0_1px_2px_rgba(0,0,0,0.02)] hover:shadow-sm transition-all duration-200 cursor-pointer min-h-[88px]"
    :class="cardBorderClass"
    :data-task-item="task.id"
    @click="openDrawer"
    @contextmenu.prevent="onContextMenu"
    @paste="onPaste"
    tabindex="0"
  >
    <!-- Top Row -->
    <div class="flex items-start">
      <button @click.stop="toggleStatus" class="mr-4 mt-0.5 flex-shrink-0 transition-transform active:scale-95 focus:outline-none">
        <Circle v-if="task.status === 'todo'" class="w-5 h-5 text-slate-300 hover:text-blue-500 transition-colors" />
        <PlayCircle v-else-if="task.status === 'in_progress'" class="w-5 h-5 text-blue-500" />
        <CheckCircle2 v-else class="w-5 h-5 text-emerald-500" />
      </button>

      <div class="flex-1 min-w-0">

        <!-- Title -->
        <span
          :class="[
            'text-[15px] font-medium block transition-colors duration-200',
            task.status === 'completed' ? 'text-slate-400' : 'text-slate-800'
          ]"
        >
          {{ task.title }}
        </span>

        <!-- Quick Metadata & Rendered Markdown -->
        <div>
          <div v-if="renderedMarkdown" class="prose prose-sm prose-slate max-w-none prose-p:my-1 prose-ul:my-1 prose-ol:my-1 opacity-70 mb-2 line-clamp-3 text-[13px]" v-html="renderedMarkdown"></div>

          <div class="flex flex-wrap items-center gap-3 mt-1.5 pr-10 text-[11px] text-slate-400">
            <span v-if="showProjectBadge" class="flex items-center space-x-1 px-1.5 py-0.5 rounded-md bg-slate-50 border border-slate-100 text-slate-500" :title="'所属项目: ' + taskProject!.name">
              <span
                class="w-1.5 h-1.5 rounded-full flex-shrink-0"
                :style="{ backgroundColor: taskProject!.color }"
              ></span>
              <span>{{ taskProject!.name }}</span>
            </span>
            <span
              v-if="task.remote"
              class="flex items-center space-x-1 px-1.5 py-0.5 rounded-md bg-indigo-50 border border-indigo-100 text-indigo-600"
              :title="`来源：${sourceLabel}（${task.remote.site_name} #${task.remote.remote_id}，原始状态 ${task.remote.raw_status || '未知'}）`"
            >
              <Link2 class="w-3 h-3" />
              <span class="font-medium">{{ sourceLabel }}</span>
              <span class="text-indigo-400">·</span>
              <span class="truncate max-w-[9rem]">{{ task.remote.site_name }} #{{ task.remote.remote_id }}</span>
              <span class="text-indigo-400">·</span>
              <span>{{ remoteStateLabel }}</span>
            </span>
            <span class="flex items-center space-x-1" title="录入时间">
              <span>录入: {{ formatDate(task.created_at) }}</span>
            </span>
            <span v-if="task.due_date" class="flex items-center space-x-1" title="任务时间">
              <Calendar class="w-3 h-3" />
              <span>{{ formatDate(task.due_date) }}</span>
            </span>
            <span v-if="task.started_at" class="flex items-center space-x-1" title="开始时间">
              <PlayCircle class="w-3 h-3" />
              <span>开始 {{ formatDate(task.started_at) }}</span>
            </span>
            <span v-if="task.completed_at || task.status === 'completed'" class="flex items-center space-x-1 text-emerald-500" title="完成时间">
              <CheckCircle2 class="w-3 h-3" />
              <span>{{ task.completed_at ? formatDate(task.completed_at) : '已完成' }}</span>
            </span>
            <span v-if="durationText" class="flex items-center space-x-1" title="已耗时">
              <Clock class="w-3 h-3" />
              <span>{{ durationText }}</span>
            </span>
            <span
              v-if="mySubtasks.length"
              class="flex items-center space-x-1 px-1.5 py-0.5 rounded-md bg-slate-50 border border-slate-100 text-slate-500"
              :title="`子任务进度 ${subtaskDone}/${mySubtasks.length}`"
            >
              <ListChecks class="w-3 h-3" />
              <span class="tabular-nums">{{ subtaskDone }}/{{ mySubtasks.length }}</span>
            </span>
            <span
              v-if="allSubtasksDone && task.status !== 'completed'"
              class="flex items-center space-x-1 px-1.5 py-0.5 rounded-md bg-emerald-50 border border-emerald-100 text-emerald-600"
              title="子任务已全部完成，主任务状态需手动修改"
            >
              <CheckCircle2 class="w-3 h-3" />
              <span>子任务已全部完成</span>
            </span>
          </div>
        </div>
      </div>

      <!-- Priority Toggle -->
      <button
        @click.stop="changePriority"
        :class="['ml-3 mt-0.5 flex-shrink-0 flex items-center space-x-1 text-[11px] px-2 py-1 rounded-md border font-medium transition-colors', priorityInfo.color]"
        title="切换优先级"
      >
        <Flag class="w-3 h-3" :class="priorityInfo.iconColor" />
        <span>{{ priorityInfo.text }}</span>
      </button>
    </div>

    <!-- Image Thumbnails (Always visible at bottom) -->
    <div v-if="attachments.length > 0" class="flex flex-wrap gap-2 mt-3 pl-9 pr-10">
      <div v-for="(img, idx) in attachments" :key="idx" class="relative group/img">
        <img @click.stop="uiStore.openPreview(attachments, idx)" :src="img" class="h-16 w-16 object-cover rounded-md border border-slate-200 shadow-sm cursor-pointer hover:opacity-90 transition-opacity" title="点击放大预览" />
        <button @click.stop="removeImage(idx)" class="absolute -top-1.5 -right-1.5 bg-rose-500 text-white rounded-full p-0.5 opacity-0 group-hover/img:opacity-100 transition-opacity z-10" title="删除图片">
          <X class="w-3 h-3" />
        </button>
      </div>
    </div>

    <!-- Context Menu -->
    <Teleport to="body">
      <div v-if="contextMenu.show" class="fixed inset-0 z-[130]" data-no-collapse @click="closeContextMenu" @contextmenu.prevent="closeContextMenu">
        <div
          class="absolute w-44 bg-white rounded-xl shadow-xl border border-slate-100 py-1.5"
          :style="{ left: contextMenu.x + 'px', top: contextMenu.y + 'px' }"
          @click.stop
        >
          <!-- 二级菜单：标记优先级 -->
          <div class="relative">
            <button
              @click="toggleSub('priority')"
              @mouseenter="openSub = 'priority'"
              :class="['w-full flex items-center px-3 py-1.5 text-[13px] text-slate-700 transition-colors',
                       openSub === 'priority' ? 'bg-slate-50' : 'hover:bg-slate-50']"
            >
              <Flag class="w-3.5 h-3.5 mr-2.5" :class="priorityInfo.iconColor" />
              <span class="flex-1 text-left">标记优先级</span>
              <span class="text-[11px] text-slate-400 mr-1.5 shrink-0">{{ priorityInfo.text }}</span>
              <ChevronRight class="w-3.5 h-3.5 text-slate-300 shrink-0" />
            </button>

            <Transition name="submenu">
              <div
                v-if="openSub === 'priority'"
                class="absolute z-10"
                :class="submenuAnchorClass"
                :style="submenuAnchorStyle"
              >
                <div class="w-44 bg-white rounded-xl shadow-xl shadow-slate-900/10 border border-slate-100 py-1.5">
                  <button
                    v-for="opt in priorityOptions"
                    :key="opt.value"
                    @click="setPriority(opt.value)"
                    class="w-full flex items-center px-3 py-1.5 text-[13px] text-slate-700 hover:bg-slate-50 transition-colors"
                  >
                    <Flag class="w-3.5 h-3.5 mr-2.5" :class="opt.iconColor" />
                    <span class="flex-1 text-left">{{ opt.text }}</span>
                    <Check v-if="task.priority === opt.value" class="w-3.5 h-3.5 text-blue-500 shrink-0" />
                  </button>
                </div>
              </div>
            </Transition>
          </div>

          <!-- 二级菜单：设置项目 -->
          <div class="relative">
            <button
              @click="toggleSub('project')"
              @mouseenter="openSub = 'project'"
              :class="['w-full flex items-center px-3 py-1.5 text-[13px] text-slate-700 transition-colors',
                       openSub === 'project' ? 'bg-slate-50' : 'hover:bg-slate-50']"
            >
              <span class="w-2 h-2 rounded-full mr-3 shrink-0" :style="{ backgroundColor: taskProject?.color || '#cbd5e1' }"></span>
              <span class="flex-1 text-left">设置项目</span>
              <span class="text-[11px] text-slate-400 mr-1.5 shrink-0 max-w-[3.5rem] truncate">{{ taskProject?.name || '—' }}</span>
              <ChevronRight class="w-3.5 h-3.5 text-slate-300 shrink-0" />
            </button>

            <Transition name="submenu">
              <div
                v-if="openSub === 'project'"
                class="absolute z-10"
                :class="submenuAnchorClass"
                :style="submenuAnchorStyle"
              >
                <div class="w-44 bg-white rounded-xl shadow-xl shadow-slate-900/10 border border-slate-100 py-1.5">
                  <div class="max-h-64 overflow-y-auto">
                    <button
                      v-for="proj in projectStore.activeProjects"
                      :key="proj.id"
                      @click="moveToProject(proj.id)"
                      class="w-full flex items-center px-3 py-1.5 text-[13px] text-slate-700 hover:bg-slate-50 transition-colors"
                    >
                      <span class="w-2 h-2 rounded-full mr-2.5 shrink-0" :style="{ backgroundColor: proj.color }"></span>
                      <span class="flex-1 text-left truncate">{{ proj.name }}</span>
                      <Check v-if="task.project_id === proj.id" class="w-3.5 h-3.5 text-blue-500 shrink-0" />
                    </button>
                  </div>
                </div>
              </div>
            </Transition>
          </div>

          <div class="my-1 border-t border-slate-100" @mouseenter="openSub = null"></div>

          <button
            @click="deleteFromMenu"
            @mouseenter="openSub = null"
            class="w-full flex items-center px-3 py-1.5 text-[13px] text-rose-600 hover:bg-rose-50 transition-colors"
          >
            <Trash2 class="w-3.5 h-3.5 mr-2.5" />
            <span>删除任务</span>
          </button>
        </div>
      </div>
    </Teleport>

    <!-- Delete Button (always visible at bottom-right) -->
    <button
      @click.stop="del"
      class="absolute bottom-3 right-3 p-1.5 text-slate-300 hover:text-rose-500 hover:bg-rose-50 rounded-lg transition-colors z-10"
      title="删除任务"
    >
      <Trash2 class="w-4 h-4" />
    </button>

  </div>
</template>

<style scoped>
.fade-enter-active,
.fade-leave-active {
  transition: opacity 0.2s ease;
}
.fade-enter-from,
.fade-leave-to {
  opacity: 0;
}
</style>
