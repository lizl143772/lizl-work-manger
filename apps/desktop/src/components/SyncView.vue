<script setup lang="ts">
import { ref, computed, onMounted } from 'vue';
import { useIntegrationStore } from '../stores/integrationStore';
import { useUiStore } from '../stores/uiStore';
import { useProjectStore } from '../stores/projectStore';
import type { OperationInfo } from '../types/integration';
import { api } from '../lib/api';
import {
  RefreshCw, CloudDownload, CheckCircle2, AlertTriangle, XCircle, ExternalLink, Clock3,
} from 'lucide-vue-next';

const integrationStore = useIntegrationStore();
const uiStore = useUiStore();
const projectStore = useProjectStore();

const running = ref(false);
const resolveTarget = ref<OperationInfo | null>(null);
const resolveReason = ref('');
const resolveConfirmed = ref(false);
const resolving = ref(false);

const status = computed(() => integrationStore.syncStatus);
const scopeText = computed(() => {
  const scope = status.value?.scope;
  if (!scope) return '尚未配置同步范围';
  const ids = scope.execution_ids.length ? scope.execution_ids.join(', ') : '未选择执行';
  return `执行 ${ids} · 本人相关（指派/创建/完成/关闭/取消） · 每 ${scope.interval_minutes} 分钟 · 历史 ${scope.history_days || '不限'} 天`;
});

const nextPollText = computed(() => {
  const s = status.value;
  if (!s?.last_success_at || !s.scope) return '—';
  const last = new Date(s.last_success_at).getTime();
  if (!Number.isFinite(last)) return '—';
  const next = new Date(last + s.scope.interval_minutes * 60_000);
  return next.toLocaleString('zh-CN');
});

const attentionOperations = computed(() =>
  integrationStore.operations.filter(o => o.status === 'unknown' || o.status === 'failed')
);

function formatTime(iso: string | null | undefined) {
  if (!iso) return '—';
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? iso : d.toLocaleString('zh-CN');
}

function stateLabel(state: string) {
  switch (state) {
    case 'succeeded': return '成功';
    case 'partial': return '部分成功';
    case 'failed': return '失败';
    case 'running': return '进行中';
    default: return state;
  }
}

async function load() {
  await Promise.all([
    integrationStore.loadConfig(),
    integrationStore.loadStatus(),
    integrationStore.loadOperations(),
  ]).catch(() => {});
}

onMounted(load);

async function syncNow() {
  if (!integrationStore.defaultScope) {
    uiStore.showMessage('请先在设置中配置禅道站点与执行范围', 'error');
    return;
  }
  running.value = true;
  try {
    const outcome = await integrationStore.runSync({ mode: 'full' });
    if (outcome.state === 'succeeded') {
      uiStore.showMessage(`同步完成：新增 ${outcome.tasks_created}，更新 ${outcome.tasks_updated}，快照变化 ${outcome.snapshot_updates}`, 'success');
    } else {
      uiStore.showMessage(`同步${stateLabel(outcome.state)}：${outcome.last_error || '请查看分页进度'}`, 'error');
    }
    // 同步会修改任务/计数/日历，通知各视图刷新。
    window.dispatchEvent(new Event('wm:refresh'));
  } catch (e: any) {
    uiStore.showMessage(e.message || '同步失败', 'error');
  } finally {
    running.value = false;
  }
}

function openResolve(op: OperationInfo) {
  resolveTarget.value = op;
  resolveReason.value = '';
  resolveConfirmed.value = false;
}

async function confirmResolve() {
  const op = resolveTarget.value;
  if (!op) return;
  if (!resolveConfirmed.value || !resolveReason.value.trim()) {
    uiStore.showMessage('请填写核查原因并勾选“已确认远端未创建”', 'error');
    return;
  }
  resolving.value = true;
  try {
    let expectedRevision: number | undefined;
    if (op.task_id) {
      try {
        const task = await api.getTask(op.task_id);
        expectedRevision = task.revision;
      } catch {
        // 任务可能已被清理；服务端仍会校验操作与空间
      }
    }
    const result = await integrationStore.resolveUnknown({
      operation_id: op.operation_id,
      expected_revision: expectedRevision,
      confirmed_not_created: true,
      reason: resolveReason.value.trim(),
      actor: 'desktop-ui',
    });
    uiStore.showMessage(`操作 ${result.operation.operation_id} 已解除；请重新预览发布`, 'success');
    resolveTarget.value = null;
    await integrationStore.loadOperations();
  } catch (e: any) {
    uiStore.showMessage(e.message || '解除失败', 'error');
  } finally {
    resolving.value = false;
  }
}

async function verify(opId: string) {
  try {
    const op = await integrationStore.refreshOperation(opId);
    if (!op) {
      uiStore.showMessage('未找到该操作', 'error');
      return;
    }
    uiStore.showMessage(`操作 ${op.operation_id}：${op.status}${op.remote_id ? `，远端 #${op.remote_id}` : ''}`, 'info');
  } catch (e: any) {
    uiStore.showMessage(e.message || '核查失败', 'error');
  }
}

function goSettings() {
  projectStore.currentViewId = 'settings';
}

async function openRemote(url: string | null) {
  if (!url) return;
  try {
    await api.openExternalUrl(url);
  } catch (e: any) {
    uiStore.showMessage(e.message || '打开链接失败', 'error');
  }
}
</script>

<template>
  <div class="flex-1 min-h-0 overflow-y-auto custom-scrollbar px-6 pt-5 pb-8">
    <div class="max-w-4xl space-y-4">

      <!-- 概览 -->
      <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-4">
        <div class="flex items-center gap-2">
          <CloudDownload class="w-4 h-4 text-indigo-500" />
          <h3 class="text-[14px] font-semibold text-slate-800">同步中心</h3>
          <div class="flex-1"></div>
          <button @click="goSettings" class="px-2.5 py-1.5 rounded-lg text-[12px] text-slate-600 bg-slate-100 hover:bg-slate-200">集成设置</button>
          <button
            @click="syncNow"
            :disabled="running || integrationStore.syncing"
            class="flex items-center gap-1 px-3 py-1.5 rounded-lg text-[12px] text-white bg-indigo-600 hover:bg-indigo-700 disabled:opacity-50"
          >
            <RefreshCw class="w-3.5 h-3.5" :class="(running || integrationStore.syncing) ? 'animate-spin' : ''" />
            <span>{{ (running || integrationStore.syncing) ? '同步中…' : '立即同步' }}</span>
          </button>
        </div>

        <div class="grid grid-cols-2 gap-3 mt-4 text-[12px]">
          <div class="bg-slate-50 rounded-xl px-3 py-2.5 space-y-1">
            <p class="text-slate-500">站点</p>
            <p class="text-slate-800 font-medium">{{ status?.site?.name || '未配置' }}</p>
            <p class="text-slate-400 break-all">{{ status?.site?.base_url || '' }}</p>
            <p class="text-slate-400">CLI {{ status?.site?.cli_version || '—' }} · profile {{ status?.site?.profile_ref || '默认' }}</p>
          </div>
          <div class="bg-slate-50 rounded-xl px-3 py-2.5 space-y-1">
            <p class="text-slate-500">范围</p>
            <p class="text-slate-800 font-medium">{{ scopeText }}</p>
            <p class="text-slate-400">最后成功：{{ formatTime(status?.last_success_at) }}</p>
            <p class="text-slate-400">下次预计：{{ nextPollText }}</p>
          </div>
        </div>

        <div class="mt-3 flex items-center gap-2 text-[12px]"
             :class="status?.last_error ? 'text-rose-600' : 'text-emerald-600'">
          <AlertTriangle v-if="status?.last_error" class="w-3.5 h-3.5" />
          <CheckCircle2 v-else class="w-3.5 h-3.5" />
          <span>{{ status?.last_error || '最近一次同步没有记录错误' }}</span>
        </div>

        <!-- 最近一次同步的计数 -->
        <div v-if="status?.last_outcome" class="mt-3 rounded-xl border border-slate-100 px-3 py-2.5 text-[12px] text-slate-600">
          <div class="flex items-center gap-2">
            <Clock3 class="w-3.5 h-3.5 text-slate-400" />
            <span>{{ stateLabel(status.last_outcome.state) }}</span>
            <span class="text-slate-400">{{ formatTime(status.last_outcome.finished_at) }}</span>
          </div>
          <p class="mt-1 text-slate-500">
            分页 {{ status.last_outcome.pages_done }}<span v-if="status.last_outcome.pages_total"> / {{ status.last_outcome.pages_total }}</span>
            · 看到 {{ status.last_outcome.tasks_seen }}
            · 新增 {{ status.last_outcome.tasks_created }}
            · 更新 {{ status.last_outcome.tasks_updated }}
            · 快照 {{ status.last_outcome.snapshot_updates }}
            · 重核 {{ status.last_outcome.recheck_checked }}<span v-if="status.last_outcome.recheck_pending">（待 {{ status.last_outcome.recheck_pending }}）</span>
            · 跳过 {{ status.last_outcome.tasks_skipped }}
          </p>
          <p v-if="status.last_outcome.last_error" class="mt-1 text-rose-600">{{ status.last_outcome.last_error }}</p>
          <div v-if="status.last_outcome.warnings?.length" class="mt-1 text-amber-600 space-y-0.5">
            <p v-for="(w, i) in status.last_outcome.warnings" :key="i">· {{ w }}</p>
          </div>
        </div>
      </section>

      <!-- 需要核查的操作 -->
      <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-4">
        <div class="flex items-center gap-2">
          <AlertTriangle class="w-4 h-4 text-amber-500" />
          <h3 class="text-[14px] font-semibold text-slate-800">失败 / 结果未知的发布操作</h3>
          <span class="text-[12px] text-slate-400">{{ attentionOperations.length }} 项</span>
        </div>
        <p class="text-[11px] text-slate-400 mt-1">
          结果未知时不要直接补发：先到禅道核查，再在任务详情里「绑定已有」；绑定后原操作会自动接回。
        </p>

        <div v-if="attentionOperations.length" class="mt-3 space-y-2">
          <div
            v-for="op in attentionOperations"
            :key="op.operation_id"
            class="rounded-xl border px-3 py-2.5 text-[12px]"
            :class="op.status === 'unknown' ? 'border-amber-100 bg-amber-50/60' : 'border-rose-100 bg-rose-50/60'"
          >
            <div class="flex items-center gap-2">
              <XCircle v-if="op.status === 'failed'" class="w-3.5 h-3.5 text-rose-500" />
              <AlertTriangle v-else class="w-3.5 h-3.5 text-amber-500" />
              <span class="font-medium text-slate-700">{{ op.status === 'unknown' ? '结果未知' : '失败' }}</span>
              <span class="text-slate-400">{{ op.operation_id.slice(0, 8) }}…</span>
              <div class="flex-1"></div>
              <button @click="verify(op.operation_id)" class="px-2 py-1 rounded-md bg-white/70 hover:bg-white text-[11px] text-slate-600">核查</button>
              <button
                v-if="op.status === 'unknown'"
                @click="openResolve(op)"
                class="px-2 py-1 rounded-md bg-white/70 hover:bg-white text-[11px] text-amber-700"
              >确认未创建并解除</button>
              <a
                v-if="op.web_url"
                :href="op.web_url"
                target="_blank"
                rel="noreferrer"
                @click.prevent="openRemote(op.web_url)"
                class="flex items-center gap-1 px-2 py-1 rounded-md bg-white/70 hover:bg-white text-[11px] text-indigo-600"
              >
                <ExternalLink class="w-3 h-3" /> 打开
              </a>
            </div>
            <p v-if="op.error_message" class="text-slate-500 mt-1">{{ op.error_message }}</p>
            <p v-if="op.next_action" class="text-slate-400 mt-0.5">建议：{{ op.next_action }}</p>
          </div>
        </div>
        <p v-else class="mt-3 text-[12px] text-slate-400">没有需要人工核查的操作。</p>
      </section>

      <!-- 全部操作 -->
      <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-4">
        <h3 class="text-[14px] font-semibold text-slate-800">最近操作</h3>
        <div class="mt-3 overflow-x-auto">
          <table class="w-full text-[12px]">
            <thead>
              <tr class="text-left text-slate-400 border-b border-slate-100">
                <th class="py-1.5 pr-3 font-medium">操作</th>
                <th class="py-1.5 pr-3 font-medium">状态</th>
                <th class="py-1.5 pr-3 font-medium">远端</th>
                <th class="py-1.5 pr-3 font-medium">更新时间</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="op in integrationStore.operations.slice(0, 20)" :key="op.operation_id" class="border-b border-slate-50">
                <td class="py-1.5 pr-3 text-slate-500">{{ op.kind }} · {{ op.operation_id.slice(0, 8) }}…</td>
                <td class="py-1.5 pr-3">
                  <span class="px-1.5 py-0.5 rounded-md"
                        :class="op.status === 'succeeded' ? 'bg-emerald-50 text-emerald-600' : op.status === 'unknown' ? 'bg-amber-50 text-amber-600' : op.status === 'failed' ? 'bg-rose-50 text-rose-600' : 'bg-slate-100 text-slate-500'">
                    {{ op.status }}
                  </span>
                </td>
                <td class="py-1.5 pr-3 text-slate-500">{{ op.remote_id ? `#${op.remote_id}` : '—' }}</td>
                <td class="py-1.5 pr-3 text-slate-400">{{ formatTime(op.updated_at) }}</td>
              </tr>
              <tr v-if="!integrationStore.operations.length">
                <td colspan="4" class="py-6 text-center text-slate-400">还没有发布操作</td>
              </tr>
            </tbody>
          </table>
        </div>
      </section>

      <!-- 解除 unknown 操作 -->
      <Teleport to="body">
        <div v-if="resolveTarget" class="fixed inset-0 z-[200] flex items-center justify-center p-4">
          <div class="absolute inset-0 bg-slate-900/40 backdrop-blur-sm" @click="resolveTarget = null"></div>
          <div class="relative bg-white rounded-2xl shadow-2xl border border-slate-100 w-full max-w-lg p-5 space-y-3" @click.stop>
            <div class="flex items-center gap-2">
              <AlertTriangle class="w-4 h-4 text-amber-500" />
              <h3 class="text-[15px] font-semibold text-slate-800">解除未知发布操作</h3>
            </div>
            <p class="text-[12px] text-slate-600">
              只有在人工核查并确认禅道远端**没有创建**时才使用。解除只影响原操作，不会删除任何远端数据；
              之后请重新预览并用新的 idempotency key 发布。
            </p>
            <p class="text-[11px] text-slate-400">操作 {{ resolveTarget.operation_id }} · 任务 {{ resolveTarget.task_id || '—' }}</p>
            <label class="block">
              <span class="text-[12px] text-slate-500">核查原因（写入审计）</span>
              <textarea v-model="resolveReason" rows="3" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" placeholder="例如：已在禅道按标题/时间搜索并查看执行，确认没有该任务"></textarea>
            </label>
            <label class="flex items-center gap-2 text-[12px] text-slate-600">
              <input v-model="resolveConfirmed" type="checkbox" />
              我已核查禅道，确认远端未创建该任务
            </label>
            <div class="flex justify-end gap-2">
              <button @click="resolveTarget = null" class="px-3 py-1.5 rounded-lg text-[12px] text-slate-600 hover:bg-slate-100">取消</button>
              <button
                @click="confirmResolve"
                :disabled="resolving || !resolveConfirmed || !resolveReason.trim()"
                class="px-3 py-1.5 rounded-lg text-[12px] text-white bg-amber-600 hover:bg-amber-700 disabled:opacity-50"
              >{{ resolving ? '解除中…' : '确认解除' }}</button>
            </div>
          </div>
        </div>
      </Teleport>

      <p class="text-[11px] text-slate-400">
        同步只在应用运行期间发生（启动后补拉一次，之后按范围间隔轮询）。关闭应用、电脑休眠或断网时没有实时保证；Orca 也没有禅道事件。
      </p>
    </div>
  </div>
</template>
