<script setup lang="ts">
import { ref, computed, onMounted, watch } from 'vue';
import { useIntegrationStore } from '../stores/integrationStore';
import { useUiStore } from '../stores/uiStore';
import { Bot, ShieldCheck, ShieldOff, Copy } from 'lucide-vue-next';

const integrationStore = useIntegrationStore();
const uiStore = useUiStore();

const enabled = ref(true);
const allowWrite = ref(false);
const saving = ref(false);

const status = computed(() => integrationStore.mcpStatus);

onMounted(async () => {
  await integrationStore.loadMcp();
  if (status.value) {
    enabled.value = status.value.enabled;
    allowWrite.value = status.value.allow_write;
  }
});

watch(status, (v) => {
  if (!v) return;
  enabled.value = v.enabled;
  allowWrite.value = v.allow_write;
});

async function save() {
  saving.value = true;
  try {
    await integrationStore.setMcp(enabled.value, allowWrite.value);
    uiStore.showMessage('MCP 设置已保存', 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '保存失败', 'error');
  } finally {
    saving.value = false;
  }
}

const stdioConfig = computed(() => {
  return JSON.stringify({
    mcpServers: {
      'lizl-work-manager': {
        command: 'work-manager-mcp',
        // 若不在 PATH 中，请改成 work-manager-mcp.exe 的绝对路径。
        args: [],
      },
    },
  }, null, 2);
});

async function copyText(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text);
    uiStore.showMessage(`${label}已复制`, 'success');
  } catch {
    uiStore.showMessage('复制失败，请手动选中复制', 'error');
  }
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

      <div class="flex items-center justify-between">
        <div>
          <div class="flex items-center gap-1.5">
            <component :is="allowWrite ? ShieldCheck : ShieldOff" class="w-3.5 h-3.5" :class="allowWrite ? 'text-amber-500' : 'text-slate-400'" />
            <p class="text-[13px] text-slate-700">允许 AI 写入本地任务 / 发布 / 同步</p>
          </div>
          <p class="text-[11px] text-slate-400 mt-0.5">
            默认只读。开启后，服务端每次工具调用仍会校验；不会暴露密码、任意 SQL、shell 或任意路径工具。
          </p>
        </div>
        <button
          @click="allowWrite = !allowWrite"
          :class="['relative w-9 h-5 rounded-full transition-colors shrink-0', allowWrite ? 'bg-amber-500' : 'bg-slate-300']"
        >
          <span :class="['absolute top-0.5 w-4 h-4 rounded-full bg-white shadow transition-all', allowWrite ? 'left-[18px]' : 'left-0.5']"></span>
        </button>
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
          <p>Host/Origin 校验 + Bearer 鉴权，仅 loopback</p>
        </div>
        <div class="bg-slate-50 rounded-lg px-3 py-2 space-y-0.5">
          <p class="text-slate-600 font-medium">stdio 桥</p>
          <p>work-manager-mcp（不单独打开数据库）</p>
          <p class="break-all">配置：{{ status?.config_path || '启动后显示' }}</p>
        </div>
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
          桥会读取应用写出的 mcp.json 并转发到正在运行的应用。应用未启动时返回 APP_UNAVAILABLE，不隐式启动窗口。
        </p>
      </div>

      <p class="text-[11px] text-slate-400">
        推荐把应用 MCP 作为 AI 写入口；禅道原生 MCP 可用于补充只读查询。Orca 没有禅道事件，本应用也不提供实时事件推送。
      </p>
    </div>
  </section>
</template>
