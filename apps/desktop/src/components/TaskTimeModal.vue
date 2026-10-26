<script setup lang="ts">
import { ref, computed } from 'vue';
import { formatDuration } from '../lib/duration';
import type { Task, TaskUpdateInput } from '../types/task';

/**
 * 任务 / 子任务通用的「时间规划」弹窗。
 *
 * 自带一份表单状态，保存时通过 `save` 事件把结果抛给调用方，
 * 由调用方决定写回哪里（主任务走 taskStore，子任务走 subtaskStore）。
 */
const props = defineProps<{
  task: Task;
  /** 弹窗标题，默认「时间规划」 */
  heading?: string;
}>();

const emit = defineEmits<{
  close: [];
  save: [input: TaskUpdateInput];
}>();

/** ISO 时间 → datetime-local 输入框要的本地时间字符串 */
const formatTimeInput = (iso?: string | null) => {
  if (!iso) return '';
  const d = new Date(iso);
  const tzOffset = d.getTimezoneOffset() * 60000;
  return new Date(d.getTime() - tzOffset).toISOString().slice(0, 16);
};

const dueDate = ref(formatTimeInput(props.task.due_date));
const startedAt = ref(formatTimeInput(props.task.started_at));
const completedAt = ref(formatTimeInput(props.task.completed_at));

/**
 * 「起点 → 完成时间」的精确秒数；两个前提缺一就返回 null。
 * 用时间戳现算而不是读 time_spent，是因为后者只存到分钟、显示不到秒。
 */
const autoSpentSeconds = computed(() => {
  const origin = startedAt.value || dueDate.value;
  if (!origin || !completedAt.value) return null;
  const start = new Date(origin).getTime();
  const end = new Date(completedAt.value).getTime();
  if (!Number.isFinite(start) || !Number.isFinite(end)) return null;
  return Math.max(0, Math.round((end - start) / 1000));
});

/** 落库用的分钟数（time_spent 是整数分钟）；算不出来就沿用原值 */
const autoTimeSpent = computed(() =>
  autoSpentSeconds.value === null
    ? props.task.time_spent || 0
    : Math.round(autoSpentSeconds.value / 60)
);

const autoSpentText = computed(() =>
  autoSpentSeconds.value === null ? '' : formatDuration(autoSpentSeconds.value)
);

function save() {
  emit('save', {
    due_date: dueDate.value ? new Date(dueDate.value).toISOString() : null,
    started_at: startedAt.value ? new Date(startedAt.value).toISOString() : null,
    completed_at: completedAt.value ? new Date(completedAt.value).toISOString() : null,
    time_spent: autoTimeSpent.value > 0 ? autoTimeSpent.value : null,
  });
}
</script>

<template>
  <Teleport to="body">
    <Transition name="fade">
      <div class="fixed inset-0 z-[120] flex items-center justify-center p-4" data-no-collapse>
        <div class="absolute inset-0 bg-slate-900/30 backdrop-blur-sm" @click="emit('close')"></div>

        <div class="relative bg-white rounded-xl shadow-2xl border border-slate-100 w-full max-w-sm overflow-hidden p-6" @click.stop>
          <h3 class="text-lg font-bold text-slate-900 mb-1">{{ heading || '时间规划' }}</h3>
          <p class="text-[12px] text-slate-400 mb-4 truncate">{{ task.title }}</p>

          <div class="space-y-4">
            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">任务时间 (预定)</label>
              <input v-model="dueDate" type="datetime-local" class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none" />
            </div>
            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">开始时间 (实际)</label>
              <input v-model="startedAt" type="datetime-local" class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none" />
              <p class="text-[10px] text-slate-400 mt-1">点左侧圆圈切到「进行中」时自动记录，可手动修正</p>
            </div>
            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">完成时间 (实际)</label>
              <input v-model="completedAt" type="datetime-local" class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none" />
            </div>
            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">耗时</label>
              <div class="w-full bg-slate-100 rounded-md px-3 py-2 text-sm text-slate-500 ring-1 ring-inset ring-slate-200 cursor-not-allowed">
                {{ autoSpentText || '自动计算...' }}
              </div>
              <p class="text-[10px] text-slate-400 mt-1">耗时由完成时间减去开始时间自动计算得出；没有开始时间时改用任务时间</p>
            </div>
          </div>

          <div class="mt-6 flex justify-end space-x-3">
            <button @click="emit('close')" class="px-4 py-2 rounded-lg text-sm text-slate-600 hover:bg-slate-100">取消</button>
            <button @click="save" class="px-4 py-2 rounded-lg text-sm text-white bg-blue-600 hover:bg-blue-700 shadow-sm">保存并关闭</button>
          </div>
        </div>
      </div>
    </Transition>
  </Teleport>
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
