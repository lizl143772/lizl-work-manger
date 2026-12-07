<script setup lang="ts">
import { ref, computed, onMounted, watch } from 'vue';
import type { McpPermissions } from '../types/integration';
import { useIntegrationStore } from '../stores/integrationStore';
import { useUiStore } from '../stores/uiStore';
import { Bot, ShieldCheck, ShieldOff, Copy, Layers } from 'lucide-vue-next';

const integrationStore = useIntegrationStore();
const uiStore = useUiStore();

const enabled = ref(true);
const timeoutSecs = ref(300);
const permissions = ref<McpPermissions>({
  tasks_write_local: false,
  sync_run: false,
  zentao_publish: false,
  resolve_unknown: false,
});
const saving = ref(false);

const status = computed(() => integrationStore.mcpStatus);
const liveInstances = computed(() => (status.value?.instances ?? []).filter(i => i.enabled));

const permissionRows: { key: keyof McpPermissions; label: string; hint: string }[] = [
  {
    key: 'tasks_write_local',
    label: '本地任务写',
    hint: '创建/更新本地任务；不涉及禅道远端。',
  },
  {
    key: 'sync_run',
    label: '同步执行',
    hint: '触发完整同步扫描，会修改本地镜像。',
  },
  {
    key: 'zentao_publish',
    label: '禅道发布 / 绑定',
    hint: '创建远端任务或绑定已有远端任务。',
  },
  {
    key: 'resolve_unknown',
    label: '解除未知发布操作',
    hint: '人工确认远端未创建后解除 unknown；不会自动把“查不到”当不存在。',
  },
];

onMounted(async () => {
  await integrationStore.loadMcp();
  applyStatus();
});

function applyStatus() {
  if (!status.value) return;
  enabled.value = status.value.enabled;
  timeoutSecs.value = status.value.timeout_secs || 300;
  permissions.value = { ...status.value.permissions };
}

watch(status, applyStatus);

async function save() {
  saving.value = true;
  try {
    await integrationStore.setMcp(enabled.value, { ...permissions.value }, timeoutSecs.value);
    uiStore.showMessage('MCP 设置已保存', 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '保存失败', 'error');
  } finally {
    saving.value = false;
  }
}

const stdioConfig = computed(() => {
  const env: Record<string, string> = {};
  if (liveInstances.value.length > 1 && status.value?.instance_id) {
    env.WM_MCP_INSTANCE = status.value.instance_id;
  }
  const server: Record<string, unknown> = {
    command: 'work-manager-mcp',
    args: [],
  };
  if (Object.keys(env).length) server.env = env;
  return JSON.stringify({ mcpServers: { 'lizl-work-manager': server } }, null, 2);
});

async function copyText(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text);
    uiStore.showMessage(`${label}已复制`, 'success');
  } catch {
    uiStore.showMessage('复制失败，请手动选中复制', 'error');
  }
}

function deviceTime(secs: number) {
  if (!secs) return '—';
  return new Date(secs * 1000).toLocaleTimeString('zh-CN');
}
</script>

<template>
  <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-2">
    <div class="flex items-center gap-2 pt-3 pb-1">
      <Bot class="w-4 h-4 text-indigo-500" />
      <h3 class="text-[13px] font-medium text-slate-700">AI 接入（应用 MCP）</h3>
      <div class="flex-1"></div>
      <span
        class="text-[11px] px-2 py-0.5 rounded-full"
        :class="status?.enabled ? 'bg-emerald-50 text-emerald-600' : 'bg-slate-100 text-slate-500'"
      >{{ status?.enabled ? '已启用' : '已停用' }}</span>
    </div>

    <div class="border-t border-slate-50 py-3 space-y-3">
      <div class="flex items-center justify-between">
        <div>
          <p class="text-[13px] text-slate-700">启用本机 MCP 服务</p>
          <p class="text-[11px] text-slate-400 mt-0.5">只监听 127.0.0.1；应用关闭后不可用，不承诺关闭后继续同步</p>
        </div>
        <button
          @click="enabled = !enabled"
          :class="['relative w-9 h-5 rounded-full transition-colors shrink-0', enabled ? 'bg-emerald-600' : 'bg-slate-300']"
        >
          <span :class="['absolute top-0.5 w-4 h-4 rounded-full bg-white shadow transition-all', enabled ? 'left-[18px]' : 'left-0.5']"></span>
        </button>
      </div>

      <div v-if="status?.legacy_allow_write_migrated" class="text-[11px] text-amber-700 bg-amber-50 border border-amber-100 rounded-lg px-3 py-2">
        已从旧版 allow_write 安全迁移：仅开启「本地任务写」，同步/发布/解除未知操作保持关闭。请按需逐项开启。
      </div>

      <div>
        <div class="flex items-center gap-1.5 mb-2">
          <component :is="permissions.tasks_write_local || permissions.sync_run || permissions.zentao_publish || permissions.resolve_unknown ? ShieldCheck : ShieldOff"
                     class="w-3.5 h-3.5"
                     :class="(permissions.tasks_write_local || permissions.sync_run || permissions.zentao_publish || permissions.resolve_unknown) ? 'text-amber-500' : 'text-slate-400'" />
          <p class="text-[13px] text-slate-700">写权限（按用途分开，默认全关）</p>
        </div>
        <div class="space-y-2">
          <div v-for="row in permissionRows" :key="row.key" class="flex items-center justify-between bg-slate-50 rounded-lg px-3 py-2">
            <div>
              <p class="text-[12px] text-slate-700">{{ row.label }}</p>
              <p class="text-[11px] text-slate-400">{{ row.hint }}</p>
            </div>
            <button
              @click="permissions[row.key] = !permissions[row.key]"
              :class="['relative w-9 h-5 rounded-full transition-colors shrink-0', permissions[row.key] ? 'bg-amber-500' : 'bg-slate-300']"
            >
              <span :class="['absolute top-0.5 w-4 h-4 rounded-full bg-white shadow transition-all', permissions[row.key] ? 'left-[18px]' : 'left-0.5']"></span>
            </button>
          </div>
        </div>
      </div>

      <div class="flex items-center justify-between">
        <div>
          <p class="text-[13px] text-slate-700">stdio 桥超时（秒）</p>
          <p class="text-[11px] text-slate-400 mt-0.5">长同步/发布可调大；超时只代表客户端放弃等待，服务端可能仍在执行</p>
        </div>
        <input
          type="number"
          min="30"
          max="3600"
          :value="timeoutSecs"
          @change="timeoutSecs = Math.min(3600, Math.max(30, Number(($event.target as HTMLInputElement).value) || 300))"
          class="w-24 shrink-0 bg-slate-100 rounded-lg px-2.5 py-1.5 text-[13px] text-slate-700 outline-none focus:ring-2 focus:ring-blue-200 tabular-nums"
        />
      </div>

      <div class="flex items-center gap-2">
        <button @click="save" :disabled="saving" class="px-3 py-1.5 rounded-lg text-[12px] text-white bg-indigo-600 hover:bg-indigo-700 disabled:opacity-50">
          {{ saving ? '保存中…' : '保存 MCP 设置' }}
        </button>
        <span class="text-[11px] text-slate-400">令牌已保存在本机配置文件中，不在此显示明文</span>
      </div>

      <div class="grid grid-cols-2 gap-3 text-[11px] text-slate-500 pt-1">
        <div class="bg-slate-50 rounded-lg px-3 py-2 space-y-0.5">
          <p class="text-slate-600 font-medium">Streamable HTTP</p>
          <p class="break-all">{{ status?.url || '启动后显示' }}</p>
          <p>Host/Origin 校验 + Bearer 鉴权，仅 loopback；无效 MCP-Protocol-Version 返回 400</p>
        </div>
        <div class="bg-slate-50 rounded-lg px-3 py-2 space-y-0.5">
          <p class="text-slate-600 font-medium">stdio 桥</p>
          <p>work-manager-mcp（不单独打开数据库）</p>
          <p class="break-all">配置目录：{{ status?.config_path || '启动后显示' }}</p>
        </div>
      </div>

      <div class="rounded-lg border border-slate-100 px-3 py-2">
        <div class="flex items-center gap-1.5 text-[12px] text-slate-600">
          <Layers class="w-3.5 h-3.5" />
          <span>运行中的实例（{{ liveInstances.length }}）</span>
          <span v-if="liveInstances.length > 1" class="text-amber-600">多个实例时必须让桥明确选择</span>
        </div>
        <div class="mt-1.5 space-y-1">
          <div v-for="inst in liveInstances" :key="inst.instance_id" class="text-[11px] text-slate-500 flex items-center gap-2">
            <span class="font-mono">{{ inst.instance_id }}</span>
            <span class="text-slate-400">{{ inst.app_mode }}</span>
            <span class="text-slate-400 truncate">空间 {{ inst.data_space_id || '—' }}</span>
            <span class="text-slate-300">心跳 {{ deviceTime(inst.last_seen) }}</span>
          </div>
        </div>
        <p v-if="liveInstances.length > 1" class="text-[11px] text-amber-600 mt-1">
          桥默认不会选最后写入者：请设置 WM_MCP_INSTANCE=&lt;instance_id&gt;（下方示例已自动带上当前实例）。
        </p>
      </div>

      <div>
        <div class="flex items-center gap-2 mb-1">
          <span class="text-[12px] text-slate-500">Orca / 其他 MCP 客户端配置示例（stdio）</span>
          <button @click="copyText(stdioConfig, '配置')" class="flex items-center gap-1 text-[11px] text-slate-500 hover:text-slate-700">
            <Copy class="w-3 h-3" /> 复制
          </button>
        </div>
        <pre class="text-[11px] text-slate-600 bg-slate-50 rounded-lg p-2 overflow-x-auto">{{ stdioConfig }}</pre>
        <p class="text-[11px] text-slate-400 mt-1">
          桥会读取应用写出的实例索引并转发到正在运行的应用。应用未启动时返回 APP_UNAVAILABLE，不隐式启动窗口。
        </p>
      </div>

      <p class="text-[11px] text-slate-400">
        推荐把应用 MCP 作为 AI 写入口；禅道原生 MCP 可用于补充只读查询。Orca 没有禅道事件，本应用也不提供实时事件推送。
      </p>
    </div>
  </section>
</template>
