<script setup lang="ts">
import { ref, onMounted } from 'vue';
import { open } from '@tauri-apps/plugin-dialog';
import { api } from '../lib/api';
import { useUiStore } from '../stores/uiStore';
import { useSettingsStore } from '../stores/settingsStore';
import { useTaskStore } from '../stores/taskStore';
import { useProjectStore } from '../stores/projectStore';
import { useSubtaskStore } from '../stores/subtaskStore';
import { usePasswordStore } from '../stores/passwordStore';
import { DATE_RANGE_OPTIONS, type DateRangeKey, type AppInfo } from '../types/task';
import { Copy, RotateCcw, Trash2, FolderOpen } from 'lucide-vue-next';
import IntegrationSettings from './IntegrationSettings.vue';
import McpSettings from './McpSettings.vue';

const uiStore = useUiStore();
const settingsStore = useSettingsStore();
const taskStore = useTaskStore();
const projectStore = useProjectStore();
const subtaskStore = useSubtaskStore();
const passwordStore = usePasswordStore();

const appInfo = ref<AppInfo | null>(null);
/** 数据库路径输入框（可手动填写绝对路径） */
const dbPathInput = ref('');
/** 切换数据库进行中，避免重复点击 */
const switchingDb = ref(false);

onMounted(async () => {
  try {
    appInfo.value = await api.getAppInfo();
    dbPathInput.value = appInfo.value.db_path;
  } catch {
    // 拿不到也不影响其它设置项
  }
});

/** 把输入框里的值夹到合法区间；非法输入回落到默认值 */
function clampSize(raw: string, min: number, max: number, fallback: number) {
  const n = Math.round(Number(raw));
  if (!Number.isFinite(n)) return fallback;
  return Math.min(max, Math.max(min, n));
}

function onDateRangeChange(e: Event) {
  const key = (e.target as HTMLSelectElement).value as DateRangeKey;
  taskStore.setDateRange(key);
}

/** 置顶要走 uiStore，才能同时生效到窗口并保持两处状态一致 */
async function setAlwaysOnTop(value: boolean) {
  if (uiStore.isPinned !== value) await uiStore.togglePin();
}

async function copyDbPath() {
  const path = appInfo.value?.db_path;
  if (!path) return;
  try {
    await navigator.clipboard.writeText(path);
    uiStore.showMessage('数据库路径已复制', 'success');
  } catch {
    uiStore.showMessage('复制失败，请手动选中复制', 'error');
  }
}

/**
 * 切换数据库后，所有视图手里的都是旧库的数据，必须整体重拉一遍。
 * 顺带把视图切回待办列表 —— 旧库里的项目在新库中多半不存在。
 */
async function reloadAllData() {
  taskStore.closeTask();
  projectStore.currentViewId = 'inbox';
  await projectStore.loadProjects();
  await subtaskStore.loadAll();
  await taskStore.loadTasks();
  await passwordStore.load();
  await passwordStore.loadCategories();
}

/** 切换到指定数据库文件 */
async function applyDbPath(path: string) {
  switchingDb.value = true;
  try {
    let info;
    try {
      info = await api.setDbPath(path);
    } catch (e: any) {
      // 克隆库：默认拒绝；只有用户明确确认才生成新身份。
      if (e?.code === 'CLONE_DATA_SPACE' || e?.code === 'DATA_SPACE_UNVERIFIABLE') {
        const ok = await uiStore.confirm(
          e.code === 'CLONE_DATA_SPACE' ? '检测到克隆数据库' : '无法只读确认数据库身份',
          `${e.message}

是否只为这个新文件生成新的数据空间身份？原库和备份不会被修改。`
        );
        if (!ok) return;
        info = await api.setDbPath(path, true);
      } else {
        throw e;
      }
    }
    appInfo.value = info;
    dbPathInput.value = info.db_path;
    await reloadAllData();
    uiStore.showMessage('数据库已切换', 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '切换失败', 'error');
  } finally {
    switchingDb.value = false;
  }
}

async function regenerateCloneIdentity() {
  const ok = await uiStore.confirm(
    '为当前克隆库生成新身份？',
    '只会修改当前数据库的 data_space_id，让多个克隆库可以被区分；不会动原库、备份或其他数据库文件。'
  );
  if (!ok) return;
  try {
    const info = await api.regenerateSpaceIdentity();
    appInfo.value = info;
    await reloadAllData();
    uiStore.showMessage('已为当前克隆库生成新身份', 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '生成新身份失败', 'error');
  }
}

/** 打开系统文件对话框挑一个数据库文件 */
async function browseDbFile() {
  try {
    const picked = await open({
      title: '选择数据库文件',
      multiple: false,
      directory: false,
      filters: [
        { name: 'SQLite 数据库', extensions: ['db', 'sqlite', 'sqlite3', 'db3'] },
        { name: '所有文件', extensions: ['*'] },
      ],
    });
    if (typeof picked !== 'string' || !picked) return;
    dbPathInput.value = picked;
    await applyDbPath(picked);
  } catch (e: any) {
    uiStore.showMessage(e.message || '打开文件对话框失败', 'error');
  }
}

/** 直接使用输入框里填的路径 */
async function applyTypedPath() {
  const p = dbPathInput.value.trim();
  if (!p) {
    uiStore.showMessage('请先填写数据库文件路径', 'error');
    return;
  }
  await applyDbPath(p);
}

/** 恢复默认数据库位置 */
async function resetDbPath() {
  const fallback = appInfo.value?.default_db_path || '默认位置';
  const ok = await uiStore.confirm(
    '恢复默认数据库位置？',
    `将切换回 ${fallback}，并记住这个选择。当前数据库文件不会被删除。`
  );
  if (!ok) return;
  switchingDb.value = true;
  try {
    const info = await api.resetDbPath();
    appInfo.value = info;
    dbPathInput.value = info.db_path;
    await reloadAllData();
    uiStore.showMessage('已恢复默认数据库位置', 'success');
  } catch (e: any) {
    uiStore.showMessage(e.message || '恢复失败', 'error');
  } finally {
    switchingDb.value = false;
  }
}

async function emptyTrash() {
  const ok = await uiStore.confirm(
    '清空回收站？',
    '回收站里的全部任务会被永久删除，此操作无法撤销。'
  );
  if (!ok) return;
  try {
    const n = await api.purgeDeletedTasks();
    uiStore.showMessage(n > 0 ? `已彻底删除 ${n} 条任务` : '回收站已经是空的', 'info');
  } catch (e: any) {
    uiStore.showMessage(e.message || '清空失败', 'error');
  }
}

async function resetSettings() {
  const ok = await uiStore.confirm('恢复默认设置？', '所有偏好将回到初始状态，任务数据不受影响。');
  if (!ok) return;
  settingsStore.reset();
  // 置顶的运行时状态在 uiStore 里，不走 togglePin 同步的话，
  // 存储值已回 false、窗口却仍保持置顶，重启前设置页开关会一直显示错误状态
  if (uiStore.isPinned) await uiStore.togglePin();
  uiStore.showMessage('已恢复默认设置', 'success');
}
</script>

<template>
  <div class="flex-1 min-h-0 overflow-y-auto custom-scrollbar px-6 pt-5 pb-6">
    <div class="max-w-3xl space-y-4">

      <!-- 外观与行为 -->
      <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-2">
        <h3 class="text-[13px] font-medium text-slate-700 pt-3 pb-1">外观与行为</h3>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">默认时间范围</p>
            <p class="text-[11px] text-slate-400 mt-0.5">任务列表默认展示哪个时间区间</p>
          </div>
          <select
            :value="settingsStore.settings.dateRange"
            @change="onDateRangeChange"
            class="bg-slate-100 rounded-lg px-3 py-1.5 text-[13px] text-slate-700 outline-none focus:ring-2 focus:ring-blue-200 cursor-pointer"
          >
            <option v-for="opt in DATE_RANGE_OPTIONS" :key="opt.key" :value="opt.key">{{ opt.label }}</option>
          </select>
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">侧边栏默认页</p>
            <p class="text-[11px] text-slate-400 mt-0.5">每次打开应用时侧边栏停在哪个 Tab</p>
          </div>
          <div class="flex items-center bg-slate-100 rounded-lg p-0.5">
            <button
              v-for="opt in [{ id: 'common' as const, label: '常用' }, { id: 'menu' as const, label: '菜单' }]"
              :key="opt.id"
              @click="settingsStore.patch({ sidebarTab: opt.id })"
              :class="['px-3 py-1 rounded-md text-[12px] font-medium transition-all',
                       settingsStore.settings.sidebarTab === opt.id ? 'bg-white text-slate-800 shadow-sm' : 'text-slate-500 hover:text-slate-700']"
            >
              {{ opt.label }}
            </button>
          </div>
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">日历默认统计口径</p>
            <p class="text-[11px] text-slate-400 mt-0.5">日历与趋势图默认按哪个口径统计</p>
          </div>
          <div class="flex items-center bg-slate-100 rounded-lg p-0.5">
            <button
              v-for="opt in [{ id: 'completed' as const, label: '完成' }, { id: 'created' as const, label: '创建' }]"
              :key="opt.id"
              @click="settingsStore.patch({ calendarMetric: opt.id })"
              :class="['px-3 py-1 rounded-md text-[12px] font-medium transition-all',
                       settingsStore.settings.calendarMetric === opt.id ? 'bg-white text-slate-800 shadow-sm' : 'text-slate-500 hover:text-slate-700']"
            >
              {{ opt.label }}
            </button>
          </div>
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">日历明细面板默认展开</p>
            <p class="text-[11px] text-slate-400 mt-0.5">收起后日历能铺满宽度，格子里显示的字更多</p>
          </div>
          <button
            @click="settingsStore.patch({ calendarDetailOpen: !settingsStore.settings.calendarDetailOpen })"
            :class="['relative w-9 h-5 rounded-full transition-colors shrink-0',
                     settingsStore.settings.calendarDetailOpen ? 'bg-blue-600' : 'bg-slate-300']"
            :title="settingsStore.settings.calendarDetailOpen ? '已展开' : '已收起'"
          >
            <span
              :class="['absolute top-0.5 w-4 h-4 rounded-full bg-white shadow transition-all',
                       settingsStore.settings.calendarDetailOpen ? 'left-[18px]' : 'left-0.5']"
            ></span>
          </button>
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">每周起始日</p>
            <p class="text-[11px] text-slate-400 mt-0.5">影响日历表头的排列</p>
          </div>
          <div class="flex items-center bg-slate-100 rounded-lg p-0.5">
            <button
              v-for="opt in [{ id: 1 as const, label: '周一' }, { id: 0 as const, label: '周日' }]"
              :key="opt.id"
              @click="settingsStore.patch({ weekStartsOn: opt.id })"
              :class="['px-3 py-1 rounded-md text-[12px] font-medium transition-all',
                       settingsStore.settings.weekStartsOn === opt.id ? 'bg-white text-slate-800 shadow-sm' : 'text-slate-500 hover:text-slate-700']"
            >
              {{ opt.label }}
            </button>
          </div>
        </div>
      </section>

      <!-- 窗口 -->
      <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-2">
        <h3 class="text-[13px] font-medium text-slate-700 pt-3 pb-1">窗口</h3>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">保持置顶</p>
            <p class="text-[11px] text-slate-400 mt-0.5">窗口始终显示在最前面，启动时自动生效</p>
          </div>
          <button
            @click="setAlwaysOnTop(!uiStore.isPinned)"
            :class="['relative w-9 h-5 rounded-full transition-colors shrink-0',
                     uiStore.isPinned ? 'bg-blue-600' : 'bg-slate-300']"
          >
            <span
              :class="['absolute top-0.5 w-4 h-4 rounded-full bg-white shadow transition-all',
                       uiStore.isPinned ? 'left-[18px]' : 'left-0.5']"
            ></span>
          </button>
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">小窗尺寸</p>
            <p class="text-[11px] text-slate-400 mt-0.5">切换到小窗模式时使用的窗口大小（最小 320 × 400）</p>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <input
              type="number"
              min="320"
              max="1200"
              :value="settingsStore.settings.miniWidth"
              @change="settingsStore.patch({ miniWidth: clampSize(($event.target as HTMLInputElement).value, 320, 1200, 380) })"
              class="w-20 bg-slate-100 rounded-lg px-2.5 py-1.5 text-[13px] text-slate-700 outline-none focus:ring-2 focus:ring-blue-200 tabular-nums"
            />
            <span class="text-[12px] text-slate-400">×</span>
            <input
              type="number"
              min="400"
              max="1200"
              :value="settingsStore.settings.miniHeight"
              @change="settingsStore.patch({ miniHeight: clampSize(($event.target as HTMLInputElement).value, 400, 1200, 560) })"
              class="w-20 bg-slate-100 rounded-lg px-2.5 py-1.5 text-[13px] text-slate-700 outline-none focus:ring-2 focus:ring-blue-200 tabular-nums"
            />
          </div>
        </div>
      </section>

      <!-- 禅道集成 -->
      <IntegrationSettings />

      <!-- 应用 MCP -->
      <McpSettings />

      <!-- 数据 -->
      <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-2">
        <h3 class="text-[13px] font-medium text-slate-700 pt-3 pb-1">数据</h3>

        <div class="py-3 border-t border-slate-50">
          <p class="text-[13px] text-slate-700">数据库位置</p>
          <div class="flex items-center gap-2 mt-2">
            <code class="flex-1 min-w-0 truncate bg-slate-50 border border-slate-100 rounded-lg px-3 py-2 text-[12px] text-slate-600">
              {{ appInfo?.db_path || '读取中…' }}
            </code>
            <button
              @click="copyDbPath"
              :disabled="!appInfo"
              class="flex items-center space-x-1 px-2.5 py-2 rounded-lg text-[12px] text-slate-600 bg-slate-100 hover:bg-slate-200 transition-colors shrink-0 disabled:opacity-40"
            >
              <Copy class="w-3 h-3" />
              <span>复制</span>
            </button>
          </div>
          <p class="text-[11px] text-slate-400 mt-1.5">所有数据都存本地这个 SQLite 文件里，复制它即可做备份</p>
          <p class="text-[11px] text-amber-600 mt-1.5">
            注意：密码库中的密码以明文保存在这个数据库里，请注意设备与备份文件的安全
          </p>
          <p v-if="appInfo?.startup_notice" class="text-[11px] text-amber-600 mt-1.5">
            {{ appInfo.startup_notice }}
          </p>
          <div v-if="appInfo?.clone_warning" class="text-[11px] text-amber-700 bg-amber-50 border border-amber-100 rounded-lg px-3 py-2 mt-2 space-y-1">
            <p>{{ appInfo.clone_warning }}</p>
            <button @click="regenerateCloneIdentity" class="px-2 py-1 rounded-md text-[11px] text-white bg-amber-600 hover:bg-amber-700">
              为当前克隆库生成新身份
            </button>
          </div>
        </div>

        <!-- 更换数据库文件 -->
        <div class="py-3 border-t border-slate-50">
          <p class="text-[13px] text-slate-700">更换数据库文件</p>
          <p class="text-[11px] text-slate-400 mt-0.5">切换后立即生效，并记住这个位置，下次启动直接用它</p>
          <div class="flex items-center gap-2 mt-2">
            <input
              v-model="dbPathInput"
              placeholder="数据库文件的完整路径，例如 D:\data\tasks.db"
              :disabled="switchingDb"
              class="flex-1 min-w-0 bg-slate-50 border border-slate-100 rounded-lg px-3 py-2 text-[12px] text-slate-600 outline-none focus:ring-2 focus:ring-blue-200 disabled:opacity-50"
            />
            <button
              @click="browseDbFile"
              :disabled="switchingDb"
              class="flex items-center space-x-1 px-2.5 py-2 rounded-lg text-[12px] text-slate-600 bg-slate-100 hover:bg-slate-200 transition-colors shrink-0 disabled:opacity-40"
            >
              <FolderOpen class="w-3 h-3" />
              <span>浏览</span>
            </button>
            <button
              @click="applyTypedPath"
              :disabled="switchingDb"
              class="px-2.5 py-2 rounded-lg text-[12px] text-white bg-blue-600 hover:bg-blue-700 transition-colors shrink-0 disabled:opacity-40"
            >
              应用
            </button>
          </div>
          <div class="flex items-center gap-3 mt-2">
            <button
              @click="resetDbPath"
              :disabled="switchingDb"
              class="flex items-center space-x-1 px-2.5 py-1.5 rounded-lg text-[12px] text-slate-600 bg-slate-100 hover:bg-slate-200 transition-colors shrink-0 disabled:opacity-40"
            >
              <RotateCcw class="w-3 h-3" />
              <span>恢复默认位置</span>
            </button>
            <span class="text-[11px] text-slate-400 truncate">默认位置：{{ appInfo?.default_db_path || '—' }}</span>
          </div>
          <p class="text-[11px] text-slate-400 mt-1.5">切换只改「用哪个文件」，不会删除或改动原来的数据库文件</p>
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">回收站保留天数</p>
            <p class="text-[11px] text-slate-400 mt-0.5">超期自动清理；填 0 表示永久保留、不自动清理</p>
          </div>
          <input
            type="number"
            min="0"
            max="365"
            :value="settingsStore.settings.trashRetentionDays"
            @change="settingsStore.patch({ trashRetentionDays: clampSize(($event.target as HTMLInputElement).value, 0, 365, 30) })"
            class="w-20 shrink-0 bg-slate-100 rounded-lg px-2.5 py-1.5 text-[13px] text-slate-700 outline-none focus:ring-2 focus:ring-blue-200 tabular-nums"
          />
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">清空回收站</p>
            <p class="text-[11px] text-slate-400 mt-0.5">永久删除回收站里的全部任务，无法撤销</p>
          </div>
          <button
            @click="emptyTrash"
            class="flex items-center space-x-1 px-3 py-1.5 rounded-lg text-[12px] text-rose-600 bg-rose-50 hover:bg-rose-100 transition-colors shrink-0"
          >
            <Trash2 class="w-3 h-3" />
            <span>清空</span>
          </button>
        </div>

        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <div>
            <p class="text-[13px] text-slate-700">恢复默认设置</p>
            <p class="text-[11px] text-slate-400 mt-0.5">只重置偏好，不影响任何任务数据</p>
          </div>
          <button
            @click="resetSettings"
            class="flex items-center space-x-1 px-3 py-1.5 rounded-lg text-[12px] text-slate-600 bg-slate-100 hover:bg-slate-200 transition-colors shrink-0"
          >
            <RotateCcw class="w-3 h-3" />
            <span>恢复默认</span>
          </button>
        </div>
      </section>

      <!-- 关于 -->
      <section class="bg-white rounded-2xl border border-slate-100 shadow-sm px-5 py-2">
        <h3 class="text-[13px] font-medium text-slate-700 pt-3 pb-1">关于</h3>
        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <p class="text-[13px] text-slate-700">版本</p>
          <p class="text-[13px] text-slate-500 tabular-nums">{{ appInfo?.version || '—' }}</p>
        </div>
        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <p class="text-[13px] text-slate-700">数据库 schema 版本</p>
          <p class="text-[13px] text-slate-500 tabular-nums">v{{ appInfo?.schema_version ?? '—' }}</p>
        </div>
        <div class="flex items-center justify-between py-3 border-t border-slate-50">
          <p class="text-[13px] text-slate-700">技术栈</p>
          <p class="text-[13px] text-slate-500">Tauri 2 · Vue 3 · Rust · SQLite</p>
        </div>
        <p class="text-[11px] text-slate-400 py-3 border-t border-slate-50">
          数据完全存于本地，无云端同步。建议定期复制数据库文件做备份。
        </p>
      </section>

    </div>
  </div>
</template>

<style scoped>
.custom-scrollbar::-webkit-scrollbar {
  width: 4px;
}
.custom-scrollbar::-webkit-scrollbar-track {
  background: transparent;
}
.custom-scrollbar::-webkit-scrollbar-thumb {
  background-color: transparent;
  border-radius: 4px;
}
.custom-scrollbar:hover::-webkit-scrollbar-thumb {
  background-color: #cbd5e1;
}
</style>
