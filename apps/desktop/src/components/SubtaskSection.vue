<script setup lang="ts">
import { ref, computed, nextTick } from 'vue';
import { useSubtaskStore } from '../stores/subtaskStore';
import { useUiStore } from '../stores/uiStore';
import { formatDuration, taskDurationText } from '../lib/duration';
import { Plus, Circle, PlayCircle, CheckCircle2, Trash2, Clock, ListChecks, Pencil } from 'lucide-vue-next';
import type { Task, TaskStatus, TaskUpdateInput } from '../types/task';
import TaskTimeModal from './TaskTimeModal.vue';

const props = defineProps<{ parentId: string }>();

const subtaskStore = useSubtaskStore();
const uiStore = useUiStore();

const subtasks = computed(() => subtaskStore.of(props.parentId));
const total = computed(() => subtasks.value.length);
const done = computed(() => subtasks.value.filter(t => t.status === 'completed').length);
const progress = computed(() => (total.value ? Math.round((done.value / total.value) * 100) : 0));
const allDone = computed(() => total.value > 0 && done.value === total.value);

// ---------- 快捷添加 ----------

const newTitle = ref('');
const inputRef = ref<HTMLInputElement | null>(null);
const adding = ref(false);

async function add() {
  const title = newTitle.value.trim();
  if (!title || adding.value) return;
  adding.value = true;
  try {
    await subtaskStore.add(props.parentId, title);
    newTitle.value = '';
    // 保持焦点，方便连续录入多条子任务
    await nextTick();
    inputRef.value?.focus();
  } catch (e: any) {
    uiStore.showMessage(e.message || '添加子任务失败', 'error');
  } finally {
    adding.value = false;
  }
}

// ---------- 状态 / 删除 / 时间 ----------

function toggleStatus(sub: Task) {
  const next: TaskStatus =
    sub.status === 'todo' ? 'in_progress' : sub.status === 'in_progress' ? 'completed' : 'todo';
  subtaskStore
    .setStatus(sub.id, next)
    .catch((e: any) => uiStore.showMessage(e.message || '更新子任务失败', 'error'));
}

async function removeSub(sub: Task) {
  const ok = await uiStore.confirm(
    '删除子任务？',
    `「${sub.title}」将被永久删除，无法恢复。`
  );
  if (!ok) return;
  try {
    await subtaskStore.remove(sub.id);
  } catch (e: any) {
    uiStore.showMessage(e.message || '删除失败', 'error');
  }
}

const timeTarget = ref<Task | null>(null);

async function saveTime(input: TaskUpdateInput) {
  const target = timeTarget.value;
  if (!target) return;
  try {
    await subtaskStore.updateDetails(target.id, input);
    timeTarget.value = null;
  } catch (e: any) {
    uiStore.showMessage(e.message || '保存失败', 'error');
  }
}

// ---------- 标题行内编辑 ----------

const editingId = ref<string | null>(null);
const editTitle = ref('');
const listRef = ref<HTMLElement | null>(null);

async function startEdit(sub: Task) {
  editingId.value = sub.id;
  editTitle.value = sub.title;
  await nextTick();
  // v-for 里的 template ref 会变成数组，这里直接按标记查更省事
  listRef.value?.querySelector<HTMLInputElement>('[data-subtask-edit]')?.focus();
}

async function commitEdit(sub: Task) {
  if (editingId.value !== sub.id) return;
  const title = editTitle.value.trim();
  editingId.value = null;
  if (!title || title === sub.title) return;
  try {
    await subtaskStore.updateDetails(sub.id, { title });
  } catch (e: any) {
    uiStore.showMessage(e.message || '重命名失败', 'error');
  }
}

// ---------- 展示辅助 ----------

const formatDate = (iso: string) =>
  new Date(iso).toLocaleString('zh-CN', { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });

/** 子任务右侧的时间提示：已完成看耗时，进行中看已用时长 */
function timeHint(sub: Task): string {
  if (sub.status === 'completed') {
    const d = taskDurationText(sub);
    return d ? `耗时 ${d}` : '已完成';
  }
  if (sub.status === 'in_progress' && sub.started_at) {
    const secs = Math.max(0, Math.round((Date.now() - new Date(sub.started_at).getTime()) / 1000));
    return `已用 ${formatDuration(secs)}`;
  }
  return '';
}

/** 悬停时显示的完整时间信息 */
function timeTitle(sub: Task): string {
  const parts: string[] = [];
  if (sub.started_at) parts.push(`开始：${formatDate(sub.started_at)}`);
  if (sub.completed_at) parts.push(`完成：${formatDate(sub.completed_at)}`);
  if (sub.due_date) parts.push(`任务时间：${formatDate(sub.due_date)}`);
  return parts.join(' · ') || '点击设置时间与耗时';
}
</script>

<template>
  <div class="mt-4 rounded-xl border border-slate-100 bg-slate-50/70 px-3 py-2.5">
    <!-- Header: 标题 + 计数 + 进度条 -->
    <div class="flex items-center gap-2 mb-1.5">
      <ListChecks class="w-3.5 h-3.5 text-slate-400 flex-shrink-0" />
      <span class="text-[12px] font-medium text-slate-500">子任务</span>
      <span v-if="total" class="text-[11px] tabular-nums text-slate-400">{{ done }}/{{ total }}</span>

      <div class="flex-1"></div>

      <div v-if="total" class="w-20 h-1.5 rounded-full bg-slate-200 overflow-hidden flex-shrink-0">
        <div
          class="h-full rounded-full transition-all duration-300 ease-out"
          :class="allDone ? 'bg-emerald-500' : 'bg-blue-500'"
          :style="{ width: progress + '%' }"
        ></div>
      </div>
    </div>

    <!-- 快捷添加 -->
    <div
      class="flex items-center gap-2 px-2 py-1.5 rounded-lg transition-all focus-within:bg-white focus-within:ring-1 focus-within:ring-blue-200"
    >
      <Plus class="w-3.5 h-3.5 text-slate-300 flex-shrink-0" />
      <input
        ref="inputRef"
        v-model="newTitle"
        @keydown.enter="add"
        type="text"
        placeholder="添加子任务，回车确认"
        class="flex-1 min-w-0 bg-transparent border-0 px-0 py-0.5 text-[13px] text-slate-700 placeholder:text-slate-400 focus:outline-none focus:ring-0"
      />
      <button
        v-if="newTitle.trim()"
        @click="add"
        class="flex-shrink-0 px-2 py-0.5 rounded-md text-[11px] font-medium text-blue-600 bg-blue-50 hover:bg-blue-100 transition-colors"
      >
        添加
      </button>
    </div>

    <!-- 子任务列表 -->
    <div v-if="total" ref="listRef" class="mt-1.5 space-y-1">
      <div
        v-for="sub in subtasks"
        :key="sub.id"
        class="group/sub flex items-center gap-2.5 rounded-lg px-2 py-2.5 hover:bg-white transition-colors"
      >
        <!-- 状态圆圈：与主任务一致，点一下循环 未开始 → 进行中 → 已完成 -->
        <button @click.stop="toggleStatus(sub)" class="flex-shrink-0 transition-transform active:scale-95 focus:outline-none">
          <Circle v-if="sub.status === 'todo'" class="w-[18px] h-[18px] text-slate-300 hover:text-blue-500 transition-colors" />
          <PlayCircle v-else-if="sub.status === 'in_progress'" class="w-[18px] h-[18px] text-blue-500" />
          <CheckCircle2 v-else class="w-[18px] h-[18px] text-emerald-500" />
        </button>

        <!-- 标题（可行内编辑） -->
        <input
          v-if="editingId === sub.id"
          v-model="editTitle"
          data-subtask-edit
          @keydown.enter="commitEdit(sub)"
          @keydown.esc="editingId = null"
          @blur="commitEdit(sub)"
          type="text"
          class="flex-1 min-w-0 bg-white rounded px-1.5 py-1 text-[13px] text-slate-700 ring-1 ring-inset ring-blue-200 focus:outline-none"
        />
        <span
          v-else
          :class="[
            'flex-1 min-w-0 text-[13px] leading-5 truncate cursor-text',
            sub.status === 'completed' ? 'text-slate-400 line-through' : 'text-slate-700'
          ]"
          :title="'点击可重命名'"
          @click.stop="startEdit(sub)"
        >{{ sub.title }}</span>

        <!-- 时间信息 -->
        <span
          v-if="timeHint(sub)"
          class="flex-shrink-0 text-[11px] tabular-nums text-slate-400"
          :title="timeTitle(sub)"
        >{{ timeHint(sub) }}</span>

        <!-- 行内操作 -->
        <button
          @click.stop="startEdit(sub)"
          class="flex-shrink-0 p-1 rounded text-slate-300 opacity-0 group-hover/sub:opacity-100 hover:text-blue-500 focus:opacity-100 transition-all"
          title="重命名"
        >
          <Pencil class="w-3 h-3" />
        </button>
        <button
          @click.stop="timeTarget = sub"
          class="flex-shrink-0 p-1 rounded text-slate-300 opacity-0 group-hover/sub:opacity-100 hover:text-blue-500 focus:opacity-100 transition-all"
          title="时间与耗时"
        >
          <Clock class="w-3 h-3" />
        </button>
        <button
          @click.stop="removeSub(sub)"
          class="flex-shrink-0 p-1 rounded text-slate-300 opacity-0 group-hover/sub:opacity-100 hover:text-rose-500 focus:opacity-100 transition-all"
          title="删除（不可恢复）"
        >
          <Trash2 class="w-3 h-3" />
        </button>
      </div>
    </div>

    <!-- 全部完成提示：状态不联动，只提醒手动改主任务状态 -->
    <p v-if="allDone" class="mt-1.5 px-1.5 text-[11px] text-emerald-600/90">
      子任务已全部完成，主任务状态需手动修改
    </p>

    <!-- 时间规划弹窗 -->
    <TaskTimeModal
      v-if="timeTarget"
      :task="timeTarget"
      :heading="'子任务时间规划'"
      @close="timeTarget = null"
      @save="saveTime"
    />
  </div>
</template>
