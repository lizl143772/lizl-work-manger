<script setup lang="ts">
import { ref, computed, onMounted, onBeforeUnmount } from 'vue';
import { Bot, Clock, CheckCircle2, AlertCircle, PauseCircle, Activity, ChevronRight, RefreshCw } from 'lucide-vue-next';
import { api } from '../lib/api';
import { useTaskStore } from '../stores/taskStore';
import { stageLabel, type AgentInfo, type Task, type TaskActivity } from '../types/task';

const taskStore = useTaskStore();

const agents = ref<AgentInfo[]>([]);
const loading = ref(false);
const selectedAgentName = ref<string | null>(null);
const agentTasks = ref<Task[]>([]);
const agentActivities = ref<TaskActivity[]>([]);
const detailLoading = ref(false);
const nowMs = ref(Date.now());

let tickTimer: number | null = null;

const selectedAgent = computed(
  () => agents.value.find(a => a.name === selectedAgentName.value) ?? null
);

async function loadBoard() {
  loading.value = true;
  try {
    agents.value = await api.listAgents();
    if (selectedAgentName.value && agents.value.some(a => a.name === selectedAgentName.value)) {
      await loadAgentDetail(selectedAgentName.value);
    }
  } finally {
    loading.value = false;
  }
}

async function loadAgentDetail(name: string) {
  selectedAgentName.value = name;
  detailLoading.value = true;
  try {
    const [taskPage, activities] = await Promise.all([
      api.listTasks({
        assignee: name,
        statuses: ['todo', 'in_progress', 'completed'],
        page: 1,
        page_size: 50,
      }),
      api.listAgentActivities(name, 50),
    ]);
    agentTasks.value = taskPage.items;
    agentActivities.value = activities;
  } finally {
    detailLoading.value = false;
  }
}

function onDataVersion() {
  loadBoard();
}

onMounted(() => {
  loadBoard();
  window.addEventListener('wm:data-version', onDataVersion);
  tickTimer = window.setInterval(() => {
    nowMs.value = Date.now();
  }, 30_000);
});

onBeforeUnmount(() => {
  window.removeEventListener('wm:data-version', onDataVersion);
  if (tickTimer !== null) window.clearInterval(tickTimer);
});

function heartbeatState(iso: string | null): { text: string; cls: string } {
  if (!iso) return { text: '从未心跳', cls: 'bg-slate-100 text-slate-400' };
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return { text: iso, cls: 'bg-slate-100 text-slate-500' };
  const diffMin = Math.max(0, Math.floor((nowMs.value - ms) / 60_000));
  const label =
    diffMin < 1
      ? '刚刚'
      : diffMin < 60
        ? `${diffMin} 分钟前`
        : diffMin < 1440
          ? `${Math.floor(diffMin / 60)} 小时前`
          : `${Math.floor(diffMin / 1440)} 天前`;
  if (diffMin >= 120) {
    return { text: label, cls: 'bg-slate-100 text-slate-400' };
  }
  if (diffMin >= 30) {
    return { text: label, cls: 'bg-amber-50 text-amber-600 border border-amber-200' };
  }
  return { text: label, cls: 'bg-emerald-50 text-emerald-600 border border-emerald-200' };
}

function statusBadge(status: string) {
  switch (status) {
    case 'working':
      return { label: '工作中', cls: 'bg-blue-50 text-blue-600 border-blue-200', icon: Activity };
    case 'blocked':
      return { label: '阻塞/等待', cls: 'bg-amber-50 text-amber-700 border-amber-200', icon: AlertCircle };
    default:
      return { label: '空闲', cls: 'bg-slate-100 text-slate-500 border-slate-200', icon: PauseCircle };
  }
}

function kindLabel(kind: string): string {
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

function formatTime(iso: string): string {
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' });
}
</script>

<template>
  <div class="flex-1 flex min-h-0 overflow-hidden">
    <!-- 左侧：Agent 卡片网格 -->
    <div class="flex-1 overflow-y-auto custom-scrollbar p-6">
      <div class="flex items-center justify-between mb-4">
        <div class="text-xs text-slate-400">
          共 {{ agents.length }} 个已注册 Bot · 心跳 &gt;30 分钟标黄，&gt;2 小时标灰
        </div>
        <button
          @click="loadBoard"
          class="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-xs text-slate-500 hover:text-slate-800 hover:bg-white border border-transparent hover:border-slate-200 transition-colors"
        >
          <RefreshCw class="w-3.5 h-3.5" :class="{ 'animate-spin': loading }" />
          <span>刷新</span>
        </button>
      </div>

      <div v-if="agents.length === 0 && !loading" class="bg-white rounded-2xl border border-slate-100 p-12 text-center">
        <Bot class="w-10 h-10 text-slate-300 mx-auto mb-3" />
        <p class="text-sm font-medium text-slate-600">暂无已注册的 AI Bot</p>
        <p class="text-xs text-slate-400 mt-1">Bot 通过 MCP `wm_heartbeat` / `wm_claim_task` 或 CLI `wm heartbeat` 上报后会自动出现在这里</p>
      </div>

      <div class="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4">
        <div
          v-for="agent in agents"
          :key="agent.name"
          @click="loadAgentDetail(agent.name)"
          :class="[
            'bg-white rounded-2xl border p-4 cursor-pointer transition-all duration-200 hover:shadow-md',
            selectedAgentName === agent.name
              ? 'border-blue-400 ring-2 ring-blue-100 shadow-sm'
              : 'border-slate-100 hover:border-slate-200',
          ]"
        >
          <!-- 头部：名称 + 角色 + 状态 -->
          <div class="flex items-start justify-between gap-2 mb-3">
            <div class="flex items-center gap-2.5 min-w-0">
              <div class="w-9 h-9 rounded-xl bg-blue-50 text-blue-600 flex items-center justify-center flex-shrink-0">
                <Bot class="w-5 h-5" />
              </div>
              <div class="min-w-0">
                <div class="font-semibold text-sm text-slate-800 truncate">{{ agent.name }}</div>
                <div class="text-xs text-slate-400 truncate">{{ agent.role || 'AI Bot' }}</div>
              </div>
            </div>
            <span
              class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium border flex-shrink-0"
              :class="statusBadge(agent.status).cls"
            >
              <component :is="statusBadge(agent.status).icon" class="w-3 h-3" />
              {{ statusBadge(agent.status).label }}
            </span>
          </div>

          <!-- 当前任务 -->
          <div class="bg-slate-50/80 rounded-xl p-3 mb-3 space-y-2">
            <div class="flex items-center justify-between gap-2">
              <span class="text-[11px] font-medium text-slate-400">当前任务</span>
              <span
                v-if="agent.current_task_stage"
                class="text-[11px] px-1.5 py-0.5 rounded-md bg-indigo-50 text-indigo-600 font-medium"
              >
                {{ stageLabel(agent.current_task_stage) }}
              </span>
            </div>
            <div v-if="agent.current_task_title" class="text-xs font-medium text-slate-700 line-clamp-2">
              {{ agent.current_task_title }}
            </div>
            <div v-else class="text-xs text-slate-400 italic">暂无进行中任务</div>

            <!-- 进度条 -->
            <div v-if="agent.current_task_id" class="space-y-1">
              <div class="flex items-center justify-between text-[11px] text-slate-500">
                <span>进度</span>
                <span class="font-medium">{{ agent.current_task_progress ?? 0 }}%</span>
              </div>
              <div class="w-full h-1.5 bg-slate-200 rounded-full overflow-hidden">
                <div
                  class="h-full bg-blue-500 rounded-full transition-all duration-300"
                  :style="{ width: `${agent.current_task_progress ?? 0}%` }"
                ></div>
              </div>
            </div>
          </div>

          <!-- 底部：最后心跳 -->
          <div class="flex items-center justify-between text-[11px]">
            <span
              class="inline-flex items-center gap-1 px-2 py-0.5 rounded-md font-medium"
              :class="heartbeatState(agent.last_heartbeat_at).cls"
            >
              <Clock class="w-3 h-3" />
              心跳：{{ heartbeatState(agent.last_heartbeat_at).text }}
            </span>
            <span class="text-slate-400 inline-flex items-center gap-0.5">
              详情
              <ChevronRight class="w-3.5 h-3.5" />
            </span>
          </div>
        </div>
      </div>
    </div>

    <!-- 右侧：选中 Agent 的任务与最近活动 -->
    <div
      v-if="selectedAgent"
      class="w-96 border-l border-slate-100 bg-white flex flex-col min-h-0 flex-shrink-0"
    >
      <div class="px-5 py-4 border-b border-slate-100 flex items-center justify-between">
        <div>
          <h3 class="text-sm font-bold text-slate-800">{{ selectedAgent.name }}</h3>
          <p class="text-xs text-slate-400">{{ selectedAgent.role || 'AI Bot' }}</p>
        </div>
        <button
          @click="selectedAgentName = null"
          class="text-xs text-slate-400 hover:text-slate-700 px-2 py-1 rounded-md hover:bg-slate-100"
        >
          关闭
        </button>
      </div>

      <div class="flex-1 overflow-y-auto custom-scrollbar p-5 space-y-6">
        <div v-if="detailLoading" class="text-xs text-slate-400">加载中...</div>

        <!-- 负责的任务 -->
        <section>
          <h4 class="text-xs font-bold text-slate-400 uppercase tracking-wider mb-2.5">
            负责的任务 ({{ agentTasks.length }})
          </h4>
          <div v-if="agentTasks.length === 0" class="text-xs text-slate-400">暂无任务</div>
          <div v-else class="space-y-2">
            <div
              v-for="t in agentTasks"
              :key="t.id"
              @click="taskStore.openTask(t.id)"
              class="p-3 rounded-xl border border-slate-100 hover:border-blue-200 hover:bg-blue-50/30 cursor-pointer transition-colors"
            >
              <div class="flex items-start justify-between gap-2">
                <span class="text-xs font-medium text-slate-700 line-clamp-2">{{ t.title }}</span>
                <CheckCircle2 v-if="t.status === 'completed'" class="w-3.5 h-3.5 text-emerald-500 flex-shrink-0 mt-0.5" />
              </div>
              <div class="flex items-center gap-2 mt-2 text-[11px] text-slate-400">
                <span v-if="t.stage" class="px-1.5 py-0.5 rounded bg-indigo-50 text-indigo-600">
                  {{ stageLabel(t.stage) }}
                </span>
                <span>{{ t.progress ?? 0 }}%</span>
              </div>
            </div>
          </div>
        </section>

        <!-- 最近活动 -->
        <section>
          <h4 class="text-xs font-bold text-slate-400 uppercase tracking-wider mb-2.5">
            最近活动 ({{ agentActivities.length }})
          </h4>
          <div v-if="agentActivities.length === 0" class="text-xs text-slate-400">暂无活动记录</div>
          <div v-else class="space-y-3">
            <div
              v-for="act in agentActivities"
              :key="act.id"
              @click="taskStore.openTask(act.task_id)"
              class="text-xs border-l-2 border-slate-200 pl-3 py-0.5 cursor-pointer hover:border-blue-400 transition-colors"
            >
              <div class="flex items-center justify-between text-[11px] text-slate-400">
                <span class="font-medium text-slate-600">{{ kindLabel(act.kind) }}</span>
                <span>{{ formatTime(act.created_at) }}</span>
              </div>
              <p v-if="act.message" class="text-slate-700 mt-0.5">{{ act.message }}</p>
              <span v-if="act.progress !== null" class="text-[11px] text-blue-600">进度 {{ act.progress }}%</span>
            </div>
          </div>
        </section>
      </div>
    </div>
  </div>
</template>
