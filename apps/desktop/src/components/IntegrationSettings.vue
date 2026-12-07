<script setup lang="ts">
import { ref, computed, onMounted, watch } from 'vue';
import type { ExecutionInfo, SiteProbe } from '../types/integration';
import { useIntegrationStore } from '../stores/integrationStore';
import { useProjectStore } from '../stores/projectStore';
import { useUiStore } from '../stores/uiStore';
import { RefreshCw, Save, Trash2, PlugZap, ListChecks } from 'lucide-vue-next';

const integrationStore = useIntegrationStore();
const projectStore = useProjectStore();
const uiStore = useUiStore();

const selectedSiteId = ref<string>('');
const name = ref('');
const baseUrl = ref('');
const profileRef = ref('');
const account = ref('');
const displayName = ref('');
const timezone = ref('Asia/Shanghai');
const executionIds = ref<number[]>([]);
const historyDays = ref(90);
const intervalMinutes = ref(5);
const enabled = ref(true);

const testing = ref(false);
const testingSite = ref(false);
const siteProbe = ref<SiteProbe | null>(null);
const saving = ref(false);
const loadingExecutions = ref(false);
const executions = ref<ExecutionInfo[]>([]);

const sites = computed(() => integrationStore.sites);

onMounted(async () => {
  await integrationStore.loadConfig().catch(() => {});
  if (integrationStore.sites.length) {
    selectSite(integrationStore.sites[0].id);
  }
});

watch(sites, () => {
  if (!selectedSiteId.value && sites.value.length) selectSite(sites.value[0].id);
});

function selectSite(id: string) {
  selectedSiteId.value = id;
  const site = sites.value.find(s => s.id === id);
  const scope = integrationStore.scopes.find(s => s.site_id === id);
  if (!site) return;
  name.value = site.name;
  baseUrl.value = site.base_url;
  profileRef.value = site.profile_ref ?? '';
  account.value = site.account ?? '';
  displayName.value = site.display_name ?? '';
  timezone.value = site.timezone || 'Asia/Shanghai';
  executionIds.value = scope ? [...scope.execution_ids] : [];
  historyDays.value = scope?.history_days ?? 90;
  intervalMinutes.value = scope?.interval_minutes ?? 5;
  enabled.value = site.enabled;
  executions.value = [];
}

function newSite() {
  selectedSiteId.value = '';
  name.value = '';
  baseUrl.value = '';
  profileRef.value = '';
  account.value = '';
  displayName.value = '';
  timezone.value = 'Asia/Shanghai';
  siteProbe.value = null;
  executionIds.value = [];
  historyDays.value = 90;
  intervalMinutes.value = 5;
  enabled.value = true;
  executions.value = [];
}

async function probe() {
  testing.value = true;
  try {
    const p = await integrationStore.probeCli();
    if (p.available) {
      uiStore.showMessage(`禅道 CLI 可用：${p.version || '未知版本'}（${p.capabilities.length} 项能力）`, 'success');
    } else {
      uiStore.showMessage(p.error || '禅道 CLI 不可用', 'error');
    }
  } catch (e: any) {
    uiStore.showMessage(e.message || '探测失败', 'error');
  } finally {
    testing.value = false;
  }
}

async function testSite() {
  if (!selectedSiteId.value) {
    uiStore.showMessage('请先保存站点，再测试站点连通性', 'info');
    return;
  }
  testingSite.value = true;
  siteProbe.value = null;
  try {
    siteProbe.value = await integrationStore.probeSite(selectedSiteId.value);
    if (siteProbe.value.server_contact_ok) {
      uiStore.showMessage(`站点可用：读取到 ${siteProbe.value.execution_count} 个执行`, 'success');
    } else {
      uiStore.showMessage(siteProbe.value.error || '站点不可用', 'error');
    }
  } catch (e: any) {
    uiStore.showMessage(e.message || '测试站点失败', 'error');
  } finally {
    testingSite.value = false;
  }
}

async function loadExecutions() {
  if (!selectedSiteId.value) {
    uiStore.showMessage('请先保存站点，再加载执行列表', 'info');
    return;
  }
  loadingExecutions.value = true;
  try {
    executions.value = await integrationStore.listExecutions(selectedSiteId.value);
    if (!executions.value.length) uiStore.showMessage('没有读取到执行（可能账号无权限或站点版本不支持）', 'info');
  } catch (e: any) {
    uiStore.showMessage(e.message || '加载执行失败', 'error');
  } finally {
    loadingExecutions.value = false;
  }
}

function toggleExecution(id: number) {
  if (executionIds.value.includes(id)) {
    executionIds.value = executionIds.value.filter(v => v !== id);
  } else {
    executionIds.value = [...executionIds.value, id];
  }
}

function parseExecutionInput() {
  // 兼容手动填写 "12, 15" 的情况
  const manual = new Set(executionIds.value);
  executions.value.forEach(ex => {
    const box = document.getElementById(`exec-${ex.id}`) as HTMLInputElement | null;
    if (box?.checked) manual.add(ex.id);
    else manual.delete(ex.id);
  });
  return [...manual].filter(n => Number.isFinite(n) && n > 0);
}

async function save() {
  if (!name.value.trim() || !baseUrl.value.trim()) {
    uiStore.showMessage('站点名称与地址不能为空', 'error');
    return;
  }
  saving.value = true;
  try {
    const ids = executions.value.length ? parseExecutionInput() : executionIds.value;
    const site = await integrationStore.saveSite({
      name: name.value.trim(),
      base_url: baseUrl.value.trim(),
      profile_ref: profileRef.value.trim() || undefined,
      account: account.value.trim() || undefined,
      display_name: displayName.value.trim() || undefined,
      timezone: timezone.value.trim() || undefined,
      execution_ids: ids,
      history_days: historyDays.value,
      interval_minutes: intervalMinutes.value,
      enabled: enabled.value,
    }, selectedSiteId.value || undefined);
    selectedSiteId.value = site.id;
    executionIds.value = ids;
    uiStore.showMessage('禅道集成配置已保存', 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '保存失败', 'error');
  } finally {
    saving.value = false;
  }
}

async function removeSite() {
  if (!selectedSiteId.value) return;
  const ok = await uiStore.confirm(
    '解除该站点？',
    '会删除站点、同步范围与远端映射；本地任务保留，不会删除禅道上的任何数据。'
  );
  if (!ok) return;
  try {
    await integrationStore.deleteSite(selectedSiteId.value);
    newSite();
    uiStore.showMessage('站点已解除', 'info');
  } catch (e: any) {
    uiStore.showMessage(e.message || '解除失败', 'error');
  }
}

function goSync() {
  projectStore.currentViewId = 'sync';
}
</script>

<template>
  <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-2">
    <div class="flex items-center gap-2 pt-3 pb-1">
      <PlugZap class="w-4 h-4 text-indigo-500" />
      <h3 class="text-[13px] font-medium text-slate-700">禅道集成</h3>
      <div class="flex-1"></div>
      <button @click="probe" :disabled="testing" class="flex items-center gap-1 px-2.5 py-1 rounded-lg text-[11px] text-slate-600 bg-slate-100 hover:bg-slate-200 disabled:opacity-50">
        <RefreshCw class="w-3 h-3" :class="testing ? 'animate-spin' : ''" />
        <span>{{ testing ? '探测中…' : '测试 CLI' }}</span>
      </button>
      <button @click="goSync" class="px-2.5 py-1 rounded-lg text-[11px] text-indigo-600 bg-indigo-50 hover:bg-indigo-100">去同步中心</button>
    </div>

    <div v-if="integrationStore.probe" class="text-[11px] text-slate-500 border-t border-slate-50 py-2 space-y-0.5">
      <p>CLI：{{ integrationStore.probe.version || '未知版本' }} · 能力 {{ integrationStore.probe.capabilities.join(', ') || '无' }}</p>
      <p v-if="integrationStore.probe.entry">入口：{{ integrationStore.probe.entry }}</p>
    </div>

    <div class="border-t border-slate-50 py-3 space-y-3">
      <div class="flex items-center gap-2">
        <button
          v-if="selectedSiteId"
          @click="testSite"
          :disabled="testingSite"
          class="flex items-center gap-1 px-2.5 py-1.5 rounded-lg text-[12px] text-indigo-600 bg-indigo-50 hover:bg-indigo-100 disabled:opacity-50"
        >{{ testingSite ? '测试中…' : '测试站点' }}</button>
        <select v-model="selectedSiteId" @change="selectSite(selectedSiteId)" class="flex-1 bg-slate-100 rounded-lg px-2.5 py-1.5 text-[12px]">
          <option value="">（新建站点）</option>
          <option v-for="s in sites" :key="s.id" :value="s.id">{{ s.name }}{{ s.enabled ? '' : '（已停用）' }}</option>
        </select>
        <button @click="newSite" class="px-2.5 py-1.5 rounded-lg text-[12px] text-slate-600 bg-slate-100 hover:bg-slate-200">新增</button>
        <button v-if="selectedSiteId" @click="removeSite" class="flex items-center gap-1 px-2.5 py-1.5 rounded-lg text-[12px] text-rose-600 bg-rose-50 hover:bg-rose-100">
          <Trash2 class="w-3 h-3" /> 解除
        </button>
      </div>

      <div class="grid grid-cols-2 gap-3">
        <label class="block">
          <span class="text-[12px] text-slate-500">站点名称</span>
          <input v-model="name" placeholder="例如：公司禅道" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" />
        </label>
        <label class="block">
          <span class="text-[12px] text-slate-500">站点地址</span>
          <input v-model="baseUrl" placeholder="https://zentao.example.com" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" />
        </label>
        <label class="block">
          <span class="text-[12px] text-slate-500">CLI profile 引用</span>
          <input v-model="profileRef" placeholder="zentao --profile 的值；留空用默认账号" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" />
        </label>
        <label class="block">
          <span class="text-[12px] text-slate-500">账号（用于展示/身份过滤）</span>
          <input v-model="account" placeholder="远端账号名" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" />
        </label>
        <label class="block">
          <span class="text-[12px] text-slate-500">站点时区</span>
          <input v-model="timezone" placeholder="Asia/Shanghai 或 +08:00" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" />
        </label>
        <label class="block">
          <span class="text-[12px] text-slate-500">历史完成窗口（天，0=不限）</span>
          <input v-model.number="historyDays" type="number" min="0" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" />
        </label>
        <label class="block">
          <span class="text-[12px] text-slate-500">轮询间隔（分钟）</span>
          <input v-model.number="intervalMinutes" type="number" min="1" max="1440" class="mt-1 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]" />
        </label>
      </div>

      <div>
        <div class="flex items-center gap-2">
          <span class="text-[12px] text-slate-500">同步执行范围（指派给我的任务；可多选）</span>
          <div class="flex-1"></div>
          <button @click="loadExecutions" :disabled="loadingExecutions || !selectedSiteId" class="flex items-center gap-1 px-2 py-1 rounded-lg text-[11px] text-slate-600 bg-slate-100 hover:bg-slate-200 disabled:opacity-50">
            <ListChecks class="w-3 h-3" />
            <span>{{ loadingExecutions ? '加载中…' : '加载执行' }}</span>
          </button>
        </div>
        <div v-if="executions.length" class="mt-2 grid grid-cols-2 gap-1.5 max-h-40 overflow-y-auto">
          <label v-for="ex in executions" :key="ex.id" class="flex items-center gap-1.5 text-[12px] text-slate-600 bg-slate-50 rounded-md px-2 py-1">
            <input :id="`exec-${ex.id}`" type="checkbox" :checked="executionIds.includes(ex.id)" @change="toggleExecution(ex.id)" />
            <span class="truncate">{{ ex.name }}（#{{ ex.id }}）</span>
          </label>
        </div>
        <input
          v-else
          :value="executionIds.join(', ')"
          @input="executionIds = ($event.target as HTMLInputElement).value.split(',').map(v => Number(v.trim())).filter(v => Number.isFinite(v) && v > 0)"
          placeholder="执行 ID，逗号分隔，例如 12, 15"
          class="mt-2 w-full bg-slate-50 border border-slate-200 rounded-lg px-2.5 py-2 text-[12px]"
        />
      </div>

      <div class="flex items-center gap-3">
        <label class="flex items-center gap-1.5 text-[12px] text-slate-600">
          <input v-model="enabled" type="checkbox" /> 启用该站点
        </label>
        <div class="flex-1"></div>
        <button @click="save" :disabled="saving" class="flex items-center gap-1 px-3 py-1.5 rounded-lg text-[12px] text-white bg-indigo-600 hover:bg-indigo-700 disabled:opacity-50">
          <Save class="w-3 h-3" />
          <span>{{ saving ? '保存中…' : '保存配置' }}</span>
        </button>
      </div>

      <p class="text-[11px] text-slate-400">
        本应用不会保存禅道密码；同步通过本机官方 CLI 的 profile 身份执行。站点能力不支持时会在同步/发布处准确报错，不静默绕过。
      </p>
      <div v-if="siteProbe" class="text-[11px] text-slate-500 bg-slate-50 rounded-lg px-3 py-2 space-y-0.5">
        <p>本地 CLI：{{ siteProbe.cli.version || '不可用' }} · 能力 {{ siteProbe.cli.capabilities.join(', ') || '无' }}</p>
        <p>站点连通：{{ siteProbe.server_contact_ok ? '可用' : '不可用' }} · 执行 {{ siteProbe.execution_count }} 个</p>
        <p>服务器版本：{{ siteProbe.server_version || '未由 CLI 暴露（不冒充已探测）' }}</p>
        <p v-if="siteProbe.error" class="text-rose-600">{{ siteProbe.error }}</p>
      </div>
      <p v-if="integrationStore.lastError" class="text-[11px] text-rose-600">{{ integrationStore.lastError }}</p>
    </div>
  </section>
</template>
