<script setup lang="ts">
import { ref, computed, watch, onMounted } from 'vue';
import type { Task } from '../types/task';
import type {
  ExecutionInfo, PublishPreview, PublishResult, ZenTaoContext,
} from '../types/integration';
import { useIntegrationStore } from '../stores/integrationStore';
import { useUiStore } from '../stores/uiStore';
import { X, CloudUpload, RefreshCw, AlertTriangle, CheckCircle2 } from 'lucide-vue-next';

const props = defineProps<{ task: Task }>();
const emit = defineEmits<{ close: []; published: [] }>();

const integrationStore = useIntegrationStore();
const uiStore = useUiStore();

const siteId = ref('');
const executionId = ref<number | null>(null);
const executions = ref<ExecutionInfo[]>([]);
const context = ref<ZenTaoContext | null>(null);
const loadingExecutions = ref(false);
const loadingContext = ref(false);

const taskType = ref('devel');
const assignedTo = ref('');
const storyId = ref<number | null>(null);
const priority = ref<number | null>(null);
const estimate = ref<number | null>(null);
const estStarted = ref('');
const deadline = ref('');
const description = ref(props.task.description || '');

const preparing = ref(false);
const preview = ref<PublishPreview | null>(null);
const publishing = ref(false);
const result = ref<PublishResult | null>(null);

const sites = computed(() => integrationStore.sites.filter(s => s.enabled));
const canPrepare = computed(() => !!siteId.value && !!executionId.value);

onMounted(async () => {
  await integrationStore.loadConfig().catch(() => {});
  const site = integrationStore.defaultSite;
  if (site) {
    siteId.value = site.id;
    await loadExecutions();
  }
});

watch(siteId, async () => {
  executionId.value = null;
  context.value = null;
  executions.value = [];
  preview.value = null;
  if (siteId.value) await loadExecutions();
});

async function loadExecutions() {
  if (!siteId.value) return;
  loadingExecutions.value = true;
  try {
    executions.value = await integrationStore.listExecutions(siteId.value);
    if (executions.value.length === 1) {
      executionId.value = executions.value[0].id;
      await loadContext();
    }
  } catch (e: any) {
    uiStore.showMessage(e.message || '加载执行失败', 'error');
  } finally {
    loadingExecutions.value = false;
  }
}

async function loadContext() {
  if (!siteId.value || !executionId.value) return;
  loadingContext.value = true;
  context.value = null;
  try {
    const ctx = await integrationStore.getContext(siteId.value, executionId.value);
    context.value = ctx;
    if (ctx.types.length && !ctx.types.some(t => t.value === taskType.value)) {
      taskType.value = ctx.types[0].value;
    }
  } catch (e: any) {
    uiStore.showMessage(e.message || '加载发布上下文失败', 'error');
  } finally {
    loadingContext.value = false;
  }
}

async function prepare() {
  if (!canPrepare.value) return;
  preparing.value = true;
  result.value = null;
  preview.value = null;
  try {
    const p = await integrationStore.preparePublish({
      task_id: props.task.id,
      site_id: siteId.value,
      execution_id: executionId.value!,
      expected_revision: props.task.revision,
      fields: {
        task_type: taskType.value || undefined,
        assigned_to: assignedTo.value || undefined,
        story_id: storyId.value ?? undefined,
        priority: priority.value ?? undefined,
        estimate_hours: estimate.value ?? undefined,
        est_started: estStarted.value || undefined,
        deadline: deadline.value || undefined,
        description: description.value || undefined,
      },
    });
    preview.value = p;
    if (p.missing_fields.length) {
      uiStore.showMessage(`还缺字段：${p.missing_fields.join('、')}`, 'error');
    }
  } catch (e: any) {
    uiStore.showMessage(e.message || '生成预览失败', 'error');
  } finally {
    preparing.value = false;
  }
}

async function publish() {
  if (!preview.value) return;
  publishing.value = true;
  try {
    const res = await integrationStore.publishTask({
      preview_id: preview.value.preview_id,
      preview_hash: preview.value.preview_hash,
      idempotency_key: `wm-publish-${preview.value.preview_id}`,
    });
    result.value = res;
    if (res.status === 'succeeded') {
      uiStore.showMessage(`已发布到禅道 #${res.remote?.remote_id ?? ''}`, 'success');
      emit('published');
    } else if (res.status === 'unknown') {
      uiStore.showMessage('远端结果未知：请先核查；已创建则绑定已有编号，确认未创建则到同步中心解除后再重新预览发布', 'error');
    } else {
      uiStore.showMessage(res.message || '发布失败', 'error');
    }
  } catch (e: any) {
    uiStore.showMessage(e.message || '发布失败', 'error');
  } finally {
    publishing.value = false;
  }
}

async function verifyOperation() {
  if (!result.value) return;
  try {
    const op = await integrationStore.refreshOperation(result.value.operation_id);
    if (op) {
      uiStore.showMessage(`操作状态：${op.status}${op.remote_id ? `，远端 #${op.remote_id}` : ''}`, 'info');
      if (op.status === 'succeeded') emit('published');
    } else {
      uiStore.showMessage('未找到该操作', 'error');
    }
  } catch (e: any) {
    uiStore.showMessage(e.message || '核查失败', 'error');
  }
}
</script>

<template>
  <Teleport to="body">
    <div class="fixed inset-0 z-[200] flex items-center justify-center p-4">
      <div class="absolute inset-0 bg-slate-900/40 backdrop-blur-sm" @click="emit('close')"></div>
      <div class="relative bg-white rounded-2xl shadow-2xl border border-slate-100 w-full max-w-2xl max-h-[90vh] flex flex-col overflow-hidden" @click.stop>
        <div class="flex items-center gap-2 px-5 py-3 border-b border-slate-100">
          <CloudUpload class="w-4 h-4 text-indigo-500" />
          <h3 class="text-[15px] font-semibold text-slate-800">发布到禅道</h3>
          <span class="text-[12px] text-slate-400 truncate">{{ task.title }}</span>
          <div class="flex-1"></div>
          <button @click="emit('close')" class="p-1.5 rounded-lg text-slate-400 hover:bg-slate-100" title="关闭">
            <X class="w-4 h-4" />
          </button>
        </div>

        <div class="flex-1 min-h-0 overflow-y-auto px-5 py-4 space-y-4 custom-scrollbar">
          <div v-if="!sites.length" class="text-[13px] text-amber-600 bg-amber-50 border border-amber-100 rounded-lg px-3 py-2">
            还没有配置禅道站点。请先到「设置 → 禅道集成」填写站点、CLI profile 与执行范围。
          </div>

          <template v-else>
            <div class="grid grid-cols-2 gap-3">
              <label class="block">
                <span class="text-[12px] text-slate-500">站点</span>
                <select v-model="siteId" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]">
                  <option v-for="s in sites" :key="s.id" :value="s.id">{{ s.name }}</option>
                </select>
              </label>
              <label class="block">
                <span class="text-[12px] text-slate-500">执行</span>
                <select
                  v-model="executionId"
                  @change="loadContext"
                  :disabled="loadingExecutions"
                  class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px] disabled:opacity-50"
                >
                  <option :value="null">{{ loadingExecutions ? '加载中…' : '选择执行' }}</option>
                  <option v-for="ex in executions" :key="ex.id" :value="ex.id">{{ ex.name }}（#{{ ex.id }}）</option>
                </select>
              </label>
            </div>

            <div v-if="loadingContext" class="text-[12px] text-slate-400">正在读取发布上下文…</div>
            <div v-if="context" class="space-y-3">
              <div v-if="context.warnings.length" class="text-[12px] text-amber-600 bg-amber-50 border border-amber-100 rounded-lg px-3 py-2 space-y-1">
                <p v-for="(w, i) in context.warnings" :key="i">· {{ w }}</p>
              </div>

              <div class="grid grid-cols-2 gap-3">
                <label class="block">
                  <span class="text-[12px] text-slate-500">类型</span>
                  <select v-model="taskType" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]">
                    <option v-for="t in context.types" :key="t.value" :value="t.value">{{ t.label }}（{{ t.value }}）</option>
                  </select>
                </label>
                <label class="block">
                  <span class="text-[12px] text-slate-500">负责人</span>
                  <select v-model="assignedTo" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]">
                    <option value="">不指定</option>
                    <option v-for="u in context.users" :key="u.value" :value="u.value">{{ u.label }}（{{ u.value }}）</option>
                  </select>
                </label>
                <label class="block">
                  <span class="text-[12px] text-slate-500">相关需求</span>
                  <select v-model="storyId" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]">
                    <option :value="null">不关联</option>
                    <option v-for="s in context.stories" :key="s.value" :value="Number(s.value)">{{ s.label }}（#{{ s.value }}）</option>
                  </select>
                </label>
                <label class="block">
                  <span class="text-[12px] text-slate-500">优先级（1 最紧急）</span>
                  <select v-model="priority" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]">
                    <option :value="null">不发布优先级</option>
                    <option :value="1">1</option>
                    <option :value="2">2</option>
                    <option :value="3">3</option>
                    <option :value="4">4</option>
                  </select>
                </label>
                <label class="block">
                  <span class="text-[12px] text-slate-500">预计工时（小时）</span>
                  <input v-model.number="estimate" type="number" min="0" step="0.5" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]" />
                </label>
                <label class="block">
                  <span class="text-[12px] text-slate-500">预计开始</span>
                  <input v-model="estStarted" type="date" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]" />
                </label>
                <label class="block">
                  <span class="text-[12px] text-slate-500">截止日期</span>
                  <input v-model="deadline" type="date" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]" />
                </label>
              </div>

              <label class="block">
                <span class="text-[12px] text-slate-500">任务描述（远端正文）</span>
                <textarea v-model="description" rows="3" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[13px]"></textarea>
              </label>

              <div v-if="preview" class="rounded-xl border border-indigo-100 bg-indigo-50/50 p-3 space-y-2">
                <div class="flex items-center gap-2 text-[12px] text-indigo-700">
                  <CheckCircle2 class="w-3.5 h-3.5" />
                  <span>预览已生成，确认后才会真正创建远端任务。</span>
                  <span class="text-indigo-400">hash {{ preview.preview_hash.slice(0, 12) }}…</span>
                </div>
                <div v-if="preview.missing_fields.length" class="text-[12px] text-rose-600 flex items-center gap-1">
                  <AlertTriangle class="w-3.5 h-3.5" />
                  缺失字段：{{ preview.missing_fields.join('、') }}
                </div>
                <div v-if="preview.warnings.length" class="text-[12px] text-amber-700 space-y-0.5">
                  <p v-for="(w, i) in preview.warnings" :key="i">· {{ w }}</p>
                </div>
                <pre class="text-[11px] text-slate-600 bg-white/70 rounded-lg p-2 overflow-x-auto">{{ JSON.stringify(preview.normalized_payload, null, 2) }}</pre>
              </div>

              <div v-if="result" class="rounded-xl border p-3 text-[12px] space-y-1"
                   :class="result.status === 'succeeded' ? 'border-emerald-100 bg-emerald-50 text-emerald-700' : 'border-amber-100 bg-amber-50 text-amber-700'">
                <p class="font-medium">操作 {{ result.operation_id }}：{{ result.status }}</p>
                <p>{{ result.message }}</p>
                <p v-if="result.remote">远端 #{{ result.remote.remote_id }}</p>
                <button v-if="result.status === 'unknown'" @click="verifyOperation" class="mt-1 flex items-center gap-1 text-[12px] text-indigo-600 hover:text-indigo-700">
                  <RefreshCw class="w-3 h-3" /> 核查原操作
                </button>
              </div>
            </div>
          </template>
        </div>

        <div class="px-5 py-3 border-t border-slate-100 flex items-center gap-2">
          <button @click="emit('close')" class="px-3 py-1.5 rounded-lg text-[12px] text-slate-600 hover:bg-slate-100">取消</button>
          <div class="flex-1"></div>
          <button
            @click="prepare"
            :disabled="!canPrepare || preparing"
            class="px-3 py-1.5 rounded-lg text-[12px] text-slate-700 bg-slate-100 hover:bg-slate-200 disabled:opacity-50"
          >
            {{ preparing ? '生成中…' : '生成预览' }}
          </button>
          <button
            @click="publish"
            :disabled="!preview || preview.missing_fields.length > 0 || publishing || result?.status === 'succeeded'"
            class="px-3 py-1.5 rounded-lg text-[12px] text-white bg-indigo-600 hover:bg-indigo-700 disabled:opacity-50"
          >
            {{ publishing ? '发布中…' : '确认发布' }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>
