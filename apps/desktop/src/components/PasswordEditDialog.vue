<script setup lang="ts">
import { reactive, ref } from 'vue';
import { usePasswordStore } from '../stores/passwordStore';
import { useUiStore } from '../stores/uiStore';
import { Eye, EyeOff, X } from 'lucide-vue-next';
import type { PasswordEntry, PasswordCategory, CreatePasswordInput, UpdatePasswordInput } from '../types/password';

/** entry 为 null 表示新建，否则为编辑 */
const props = defineProps<{
  entry: PasswordEntry | null;
  categories: PasswordCategory[];
}>();

const emit = defineEmits<{
  close: [];
  saved: [];
}>();

const passwordStore = usePasswordStore();
const uiStore = useUiStore();

const isEdit = props.entry !== null;

const form = reactive({
  name: props.entry?.name ?? '',
  username: props.entry?.username ?? '',
  password: props.entry?.password ?? '',
  category: props.entry?.category ?? '',
  url: props.entry?.url ?? '',
  note: props.entry?.note ?? '',
});

/** 密码框默认打码，点眼睛切换明文 */
const showPassword = ref(false);
const saving = ref(false);

function close() {
  emit('close');
}

/** 把空串转成 null（后端用 null 表示「没有值」） */
function orNull(value: string): string | null {
  const t = value.trim();
  return t.length > 0 ? t : null;
}

async function submit() {
  if (!form.name.trim() || !form.password) return;

  saving.value = true;
  try {
    if (isEdit && props.entry) {
      const input: UpdatePasswordInput = {
        name: form.name.trim(),
        // 密码留空表示「不修改」，避免只想改备注却把密码清掉
        ...(form.password ? { password: form.password } : {}),
        username: orNull(form.username),
        category: orNull(form.category),
        url: orNull(form.url),
        note: form.note.trim() ? form.note : null,
      };
      await passwordStore.update(props.entry.id, input);
    } else {
      const input: CreatePasswordInput = {
        name: form.name.trim(),
        password: form.password,
        username: orNull(form.username),
        category: orNull(form.category),
        url: orNull(form.url),
        note: form.note.trim() ? form.note : null,
      };
      await passwordStore.create(input);
    }
    uiStore.showMessage(isEdit ? '已保存' : '已添加', 'success');
    emit('saved');
  } catch (e: any) {
    uiStore.showMessage(e.message || '保存失败', 'error');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <Teleport to="body">
    <Transition name="fade">
      <div class="fixed inset-0 z-[120] flex items-center justify-center p-4">
        <div class="absolute inset-0 bg-slate-900/30 backdrop-blur-sm" @click="close"></div>

        <div
          class="relative bg-white rounded-xl shadow-2xl border border-slate-100 w-full max-w-md overflow-hidden p-6 max-h-[90vh] overflow-y-auto custom-scrollbar"
          @click.stop
        >
          <div class="flex items-center justify-between mb-4">
            <h3 class="text-lg font-bold text-slate-900">{{ isEdit ? '编辑密码记录' : '新增密码记录' }}</h3>
            <button @click="close" class="p-1 rounded-lg text-slate-400 hover:text-slate-700 hover:bg-slate-100 transition-colors">
              <X class="w-4 h-4" />
            </button>
          </div>

          <div class="space-y-4">
            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">名称 <span class="text-rose-500">*</span></label>
              <input
                v-model="form.name"
                @keydown.enter="submit"
                @keydown.esc="close"
                type="text"
                placeholder="例如：阿里云控制台"
                class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none"
              />
            </div>

            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">账号</label>
              <input
                v-model="form.username"
                @keydown.enter="submit"
                type="text"
                placeholder="例如：zhangsan@example.com"
                class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none"
              />
            </div>

            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">
                密码 <span class="text-rose-500">*</span>
                <span v-if="isEdit" class="font-normal text-slate-400">（清空后保存表示不修改）</span>
              </label>
              <div class="relative">
                <input
                  v-model="form.password"
                  @keydown.enter="submit"
                  :type="showPassword ? 'text' : 'password'"
                  placeholder="输入密码"
                  class="w-full bg-slate-50 rounded-md px-3 py-2 pr-10 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none"
                />
                <button
                  type="button"
                  @click="showPassword = !showPassword"
                  class="absolute right-2 top-1/2 -translate-y-1/2 p-1 rounded text-slate-400 hover:text-slate-700 transition-colors"
                  :title="showPassword ? '隐藏密码' : '显示密码'"
                >
                  <EyeOff v-if="showPassword" class="w-4 h-4" />
                  <Eye v-else class="w-4 h-4" />
                </button>
              </div>
            </div>

            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">分类</label>
              <input
                v-model="form.category"
                @keydown.enter="submit"
                type="text"
                list="password-category-options"
                placeholder="例如：工作 / 云服务"
                class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none"
              />
              <datalist id="password-category-options">
                <option v-for="c in categories" :key="c.category" :value="c.category" />
              </datalist>
            </div>

            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">地址</label>
              <input
                v-model="form.url"
                @keydown.enter="submit"
                type="text"
                placeholder="例如：https://console.example.com"
                class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none"
              />
            </div>

            <div>
              <label class="block text-xs font-medium text-slate-500 mb-1">备注</label>
              <textarea
                v-model="form.note"
                rows="3"
                placeholder="补充说明…"
                class="w-full bg-slate-50 rounded-md px-3 py-2 text-sm text-slate-700 ring-1 ring-inset ring-slate-200 focus:ring-blue-500 focus:outline-none resize-none"
              ></textarea>
            </div>
          </div>

          <div class="mt-6 flex justify-end space-x-3">
            <button @click="close" class="px-4 py-2 rounded-lg text-sm text-slate-600 hover:bg-slate-100">取消</button>
            <button
              @click="submit"
              :disabled="!form.name.trim() || !form.password || saving"
              class="px-4 py-2 rounded-lg text-sm text-white bg-blue-600 hover:bg-blue-700 shadow-sm disabled:opacity-50 disabled:cursor-not-allowed"
            >{{ saving ? '保存中…' : (isEdit ? '保存' : '添加') }}</button>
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
