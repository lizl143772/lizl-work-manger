<script setup lang="ts">
import { ref, computed, onMounted, watch } from 'vue';
import { usePasswordStore } from '../stores/passwordStore';
import { useUiStore } from '../stores/uiStore';
import { UNCATEGORIZED } from '../types/password';
import { Search, Plus, Eye, EyeOff, Copy, Pencil, Trash2, KeyRound } from 'lucide-vue-next';
import type { PasswordEntry } from '../types/password';
import PasswordEditDialog from './PasswordEditDialog.vue';

const passwordStore = usePasswordStore();
const uiStore = useUiStore();

/** 逐条控制密码是否明文显示；只在会话内有效，刷新后回到默认打码 */
const revealed = ref<Set<string>>(new Set());

/** 编辑弹窗 */
const showDialog = ref(false);
const editing = ref<PasswordEntry | null>(null);

onMounted(async () => {
  try {
    await Promise.all([passwordStore.load(), passwordStore.loadCategories()]);
  } catch (e: any) {
    uiStore.showMessage(e.message || '加载密码记录失败', 'error');
  }
});

// 搜索防抖，避免每敲一个字就查一次
let searchTimer: number | null = null;
watch(
  () => passwordStore.keyword,
  () => {
    if (searchTimer) clearTimeout(searchTimer);
    searchTimer = window.setTimeout(() => {
      passwordStore.load().catch((e: any) => {
        uiStore.showMessage(e.message || '搜索失败', 'error');
      });
    }, 250);
  }
);

// 分类切换立即刷新
watch(
  () => passwordStore.category,
  () => {
    passwordStore.load().catch((e: any) => {
      uiStore.showMessage(e.message || '加载失败', 'error');
    });
  }
);

const hasKeyword = computed(() => passwordStore.keyword.trim().length > 0);

function toggleReveal(id: string) {
  const next = new Set(revealed.value);
  if (next.has(id)) next.delete(id);
  else next.add(id);
  revealed.value = next;
}

function isRevealed(id: string) {
  return revealed.value.has(id);
}

/** 复制密码到剪贴板；写法与设置页复制数据库路径一致 */
async function copyPassword(entry: PasswordEntry) {
  try {
    await navigator.clipboard.writeText(entry.password);
    uiStore.showMessage(`「${entry.name}」的密码已复制`, 'success');
  } catch {
    uiStore.showMessage('复制失败，请手动选中复制', 'error');
  }
}

function openCreate() {
  editing.value = null;
  showDialog.value = true;
}

function openEdit(entry: PasswordEntry) {
  editing.value = entry;
  showDialog.value = true;
}

async function removeEntry(entry: PasswordEntry) {
  const ok = await uiStore.confirm(
    '删除这条密码记录？',
    `「${entry.name}」将被永久删除，无法恢复。`
  );
  if (!ok) return;
  try {
    await passwordStore.remove(entry.id);
    uiStore.showMessage('已删除', 'info');
  } catch (e: any) {
    uiStore.showMessage(e.message || '删除失败', 'error');
  }
}
</script>

<template>
  <div class="flex-1 flex flex-col min-h-0 px-6 pt-5 pb-6">
    <!-- Toolbar -->
    <div class="flex items-center gap-3 pb-4">
      <div class="relative flex items-center">
        <Search class="w-3.5 h-3.5 text-slate-400 absolute left-2.5 pointer-events-none" />
        <input
          v-model="passwordStore.keyword"
          type="text"
          placeholder="搜索名称 / 账号 / 分类…"
          class="w-64 bg-slate-100 rounded-lg pl-8 pr-3 py-2 text-[13px] text-slate-700 placeholder:text-slate-400 outline-none focus:ring-2 focus:ring-blue-200"
        />
      </div>

      <select
        v-model="passwordStore.category"
        class="bg-slate-100 rounded-lg px-3 py-2 text-[13px] text-slate-700 outline-none focus:ring-2 focus:ring-blue-200"
      >
        <option value="">全部分类</option>
        <option v-for="c in passwordStore.categories" :key="c.category" :value="c.category">
          {{ c.category }} ({{ c.count }})
        </option>
        <option :value="UNCATEGORIZED">未分类</option>
      </select>

      <span class="text-[12px] text-slate-400">共 {{ passwordStore.total }} 条</span>

      <div class="flex-1"></div>

      <button
        @click="openCreate"
        class="flex items-center gap-1.5 px-3.5 py-2 rounded-lg text-[13px] font-medium text-white bg-blue-600 hover:bg-blue-700 shadow-sm transition-colors"
      >
        <Plus class="w-3.5 h-3.5" />
        <span>新增</span>
      </button>
    </div>

    <!-- List -->
    <div class="flex-1 min-h-0 overflow-y-auto custom-scrollbar">
      <div v-if="passwordStore.loading" class="flex justify-center py-16">
        <div class="w-6 h-6 border-2 border-slate-200 border-t-blue-500 rounded-full animate-spin"></div>
      </div>

      <div
        v-else-if="passwordStore.entries.length === 0"
        class="flex flex-col items-center justify-center py-24 text-slate-400"
      >
        <div class="w-16 h-16 bg-slate-100 rounded-full flex items-center justify-center mb-5">
          <KeyRound class="w-8 h-8 text-slate-300" />
        </div>
        <p class="text-[14px] font-medium text-slate-500">
          {{ hasKeyword ? '没有匹配的记录' : '还没有密码记录' }}
        </p>
        <p class="text-[12px] text-slate-400 mt-1">
          {{ hasKeyword ? '换个关键字试试' : '点击右上角新增，把常用账号密码记在这里' }}
        </p>
      </div>

      <template v-else>
        <div
          v-for="entry in passwordStore.entries"
          :key="entry.id"
          class="group mb-2 rounded-xl border border-slate-100 bg-white hover:border-slate-200 transition-colors px-4 py-3"
        >
          <div class="flex items-start gap-3">
            <div class="flex-1 min-w-0">
              <div class="flex items-center gap-2">
                <span class="text-[14px] font-semibold text-slate-700 truncate">{{ entry.name }}</span>
                <span
                  v-if="entry.category"
                  class="flex-shrink-0 px-2 py-0.5 rounded-full text-[11px] font-medium bg-blue-50 text-blue-600"
                >{{ entry.category }}</span>
              </div>

              <div class="mt-2 space-y-1 text-[12px] text-slate-500">
                <div v-if="entry.username" class="flex items-start gap-2">
                  <span class="w-10 flex-shrink-0 text-slate-400">账号</span>
                  <span class="text-slate-600 break-all">{{ entry.username }}</span>
                </div>
                <div class="flex items-start gap-2">
                  <span class="w-10 flex-shrink-0 text-slate-400">密码</span>
                  <span class="text-slate-600 break-all select-all">{{ isRevealed(entry.id) ? entry.password : '••••••••' }}</span>
                </div>
                <div v-if="entry.url" class="flex items-start gap-2">
                  <span class="w-10 flex-shrink-0 text-slate-400">地址</span>
                  <span class="text-slate-600 break-all select-all">{{ entry.url }}</span>
                </div>
                <div v-if="entry.note" class="flex items-start gap-2">
                  <span class="w-10 flex-shrink-0 text-slate-400">备注</span>
                  <span class="text-slate-500 break-all whitespace-pre-wrap">{{ entry.note }}</span>
                </div>
              </div>
            </div>

            <!-- Actions -->
            <div class="flex items-center gap-1 flex-shrink-0">
              <button
                @click="toggleReveal(entry.id)"
                class="p-1.5 rounded-lg text-slate-400 hover:text-blue-600 hover:bg-blue-50 transition-colors"
                :title="isRevealed(entry.id) ? '隐藏密码' : '显示密码'"
              >
                <EyeOff v-if="isRevealed(entry.id)" class="w-3.5 h-3.5" />
                <Eye v-else class="w-3.5 h-3.5" />
              </button>
              <button
                @click="copyPassword(entry)"
                class="p-1.5 rounded-lg text-slate-400 hover:text-blue-600 hover:bg-blue-50 transition-colors"
                title="复制密码"
              >
                <Copy class="w-3.5 h-3.5" />
              </button>
              <button
                @click="openEdit(entry)"
                class="p-1.5 rounded-lg text-slate-400 hover:text-blue-600 hover:bg-blue-50 transition-colors"
                title="编辑"
              >
                <Pencil class="w-3.5 h-3.5" />
              </button>
              <button
                @click="removeEntry(entry)"
                class="p-1.5 rounded-lg text-slate-400 hover:text-rose-600 hover:bg-rose-50 transition-colors"
                title="删除（不可恢复）"
              >
                <Trash2 class="w-3.5 h-3.5" />
              </button>
            </div>
          </div>
        </div>
      </template>
    </div>

    <p class="pt-3 text-[11px] text-slate-400">
      密码以明文保存在本机数据库中，请注意设备安全。
    </p>

    <!-- Edit Dialog -->
    <PasswordEditDialog
      v-if="showDialog"
      :entry="editing"
      :categories="passwordStore.categories"
      @close="showDialog = false"
      @saved="showDialog = false"
    />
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
