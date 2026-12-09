<script setup lang="ts">
import { ref, computed, onMounted, onBeforeUnmount } from 'vue';
import { BellRing, Circle, PlayCircle, CheckCircle2, RefreshCw, Sparkles, Tag } from 'lucide-vue-next';
import { api } from '../lib/api';
import { useTaskStore } from '../stores/taskStore';
import { useProjectStore } from '../stores/projectStore';
import { stageLabel, type Task } from '../types/task';

const taskStore = useTaskStore();
const projectStore = useProjectStore();

const tasks = ref<Task[]>([]);
const loading = ref(false);

const waitingOwnerTasks = computed(() =>
  tasks.value.filter(t => t.stage === 'waiting_owner')
);
const normalMyTasks = computed(() =>
  tasks.value.filter(t => t.stage !== 'waiting_owner')
);

async function loadMyTodos() {
  loading.value = true;
  try {
    tasks.value = await api.listMyTodoTasks();
  } finally {
    loading.value = false;
  }
}

async function toggleTaskStatus(task: Task) {
  const next =
    task.status === 'todo'
      ? 'in_progress'
      : task.status === 'in_progress'
        ? 'completed'
        : 'todo';
  await taskStore.updateStatus(task.id, next);
  await loadMyTodos();
}

function projectOf(projectId: string) {
  return projectStore.projects.find(p => p.id === projectId);
}

function priorityBorder(priority: number): string {
  switch (priority) {
    case 3: return 'border-l-red-500';
    case 2: return 'border-l-amber-500';
    case 1: return 'border-l-blue-500';
    default: return 'border-l-transparent';
  }
}

function onDataVersion() {
  loadMyTodos();
}

onMounted(() => {
  loadMyTodos();
  window.addEventListener('wm:data-version', onDataVersion);
});

onBeforeUnmount(() => {
  window.removeEventListener('wm:data-version', onDataVersion);
});
</script>

<template>
  <div class="flex-1 overflow-y-auto custom-scrollbar p-6 space-y-6">
    <div class="flex items-center justify-between">
      <div class="text-xs text-slate-400">
        共 {{ tasks.length }} 条待办 · 其中 {{ waitingOwnerTasks.length }} 条需要你确认
      </div>
      <button
        @click="loadMyTodos"
        class="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-xs text-slate-500 hover:text-slate-800 hover:bg-white border border-transparent hover:border-slate-200 transition-colors"
      >
        <RefreshCw class="w-3.5 h-3.5" :class="{ 'animate-spin': loading }" />
        <span>刷新</span>
      </button>
    </div>

    <!-- 等你确认（置顶） -->
    <section v-if="waitingOwnerTasks.length > 0" class="space-y-3">
      <div class="flex items-center gap-2">
        <span class="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-amber-100 text-amber-800 text-xs font-bold">
          <BellRing class="w-3.5 h-3.5" />
          等你确认 ({{ waitingOwnerTasks.length }})
        </span>
        <span class="text-xs text-slate-400">Bot 转交给你拍板或确认的任务</span>
      </div>

      <div class="space-y-2.5">
        <div
          v-for="task in waitingOwnerTasks"
          :key="task.id"
          @click="taskStore.openTask(task.id)"
          class="bg-amber-50/60 hover:bg-amber-50 border border-amber-200 border-l-4 rounded-xl px-4 py-3.5 cursor-pointer transition-all shadow-sm"
          :class="priorityBorder(task.priority)"
        >
          <div class="flex items-start gap-3">
            <button
              @click.stop="toggleTaskStatus(task)"
              class="mt-0.5 text-amber-500 hover:text-emerald-600 transition-colors flex-shrink-0"
              title="切换状态"
            >
              <PlayCircle v-if="task.status === 'in_progress'" class="w-5 h-5 text-blue-500" />
              <CheckCircle2 v-else-if="task.status === 'completed'" class="w-5 h-5 text-emerald-500" />
              <Circle v-else class="w-5 h-5" />
            </button>

            <div class="flex-1 min-w-0">
              <div class="flex items-center gap-2 flex-wrap">
                <span class="px-1.5 py-0.5 rounded bg-amber-500 text-white text-[11px] font-bold">
                  等你确认
                </span>
                <span class="text-sm font-semibold text-slate-800 truncate">{{ task.title }}</span>
              </div>
              <div class="flex items-center gap-2 mt-2 flex-wrap text-xs text-slate-500">
                <span
                  v-if="projectOf(task.project_id)"
                  class="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-white border border-slate-200 text-[11px]"
                >
                  <span class="w-1.5 h-1.5 rounded-full" :style="{ backgroundColor: projectOf(task.project_id)!.color }"></span>
                  {{ projectOf(task.project_id)!.name }}
                </span>
                <span v-if="task.external_ref" class="inline-flex items-center gap-1 px-2 py-0.5 rounded-md bg-white border border-slate-200 text-[11px]">
                  <Tag class="w-3 h-3 text-slate-400" />
                  {{ task.external_ref }}
                </span>
                <span v-if="(task.progress ?? 0) > 0" class="text-[11px] text-amber-700 font-medium">
                  进度 {{ task.progress }}%
                </span>
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>

    <!-- 我的其余待办 -->
    <section class="space-y-3">
      <div v-if="waitingOwnerTasks.length > 0" class="flex items-center gap-2 pt-2">
        <span class="text-xs font-bold text-slate-400 uppercase tracking-wider">
          我的待办 ({{ normalMyTasks.length }})
        </span>
      </div>

      <div v-if="tasks.length === 0 && !loading" class="bg-white rounded-2xl border border-slate-100 p-12 text-center">
        <Sparkles class="w-10 h-10 text-slate-300 mx-auto mb-3" />
        <p class="text-sm font-medium text-slate-600">太棒了，当前没有待办事项</p>
        <p class="text-xs text-slate-400 mt-1">指派给 me 的未完成任务或 Bot 转交「等你确认」的任务会显示在这里</p>
      </div>

      <div class="space-y-2">
        <div
          v-for="task in normalMyTasks"
          :key="task.id"
          @click="taskStore.openTask(task.id)"
          class="bg-white hover:bg-slate-50/80 border border-slate-100 border-l-4 rounded-xl px-4 py-3 cursor-pointer transition-all"
          :class="priorityBorder(task.priority)"
        >
          <div class="flex items-start gap-3">
            <button
              @click.stop="toggleTaskStatus(task)"
              class="mt-0.5 text-slate-300 hover:text-blue-500 transition-colors flex-shrink-0"
              title="切换状态"
            >
              <PlayCircle v-if="task.status === 'in_progress'" class="w-5 h-5 text-blue-500" />
              <CheckCircle2 v-else-if="task.status === 'completed'" class="w-5 h-5 text-emerald-500" />
              <Circle v-else class="w-5 h-5" />
            </button>

            <div class="flex-1 min-w-0">
              <div class="text-sm font-medium text-slate-800 truncate">{{ task.title }}</div>
              <div class="flex items-center gap-2 mt-1.5 flex-wrap text-[11px] text-slate-400">
                <span
                  v-if="projectOf(task.project_id)"
                  class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-slate-50 border border-slate-100 text-slate-500"
                >
                  <span class="w-1.5 h-1.5 rounded-full" :style="{ backgroundColor: projectOf(task.project_id)!.color }"></span>
                  {{ projectOf(task.project_id)!.name }}
                </span>
                <span v-if="task.stage" class="px-1.5 py-0.5 rounded bg-indigo-50 text-indigo-600">
                  {{ stageLabel(task.stage) }}
                </span>
                <span v-if="(task.progress ?? 0) > 0" class="text-blue-600 font-medium">
                  {{ task.progress }}%
                </span>
                <span v-if="task.external_ref" class="text-slate-400">
                  {{ task.external_ref }}
                </span>
              </div>
            </div>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>
