import { defineStore } from 'pinia';
import { ref } from 'vue';
import { api } from '../lib/api';
import { UNCATEGORIZED } from '../types/password';
import type {
  PasswordEntry,
  PasswordCategory,
  CreatePasswordInput,
  UpdatePasswordInput,
} from '../types/password';

export const usePasswordStore = defineStore('password', () => {
  const entries = ref<PasswordEntry[]>([]);
  const categories = ref<PasswordCategory[]>([]);
  /** 搜索关键字（仅会话内保留，不落盘） */
  const keyword = ref('');
  /** '' = 全部分类；UNCATEGORIZED = 未分类；其余为具体分类名 */
  const category = ref('');
  const total = ref(0);
  const loading = ref(false);

  /**
   * 请求序号：搜索是防抖触发的，先发后到的响应可能比后发先返回，
   * 那样列表会短暂显示旧结果。响应回来时序号对不上就丢弃。
   */
  let latestSeq = 0;

  /** 把前端哨兵值换成后端认识的「空串 = 未分类」 */
  function categoryParam(): string | undefined {
    if (category.value === '') return undefined;
    if (category.value === UNCATEGORIZED) return '';
    return category.value;
  }

  async function load() {
    const seq = ++latestSeq;
    loading.value = true;
    try {
      const res = await api.listPasswords({
        keyword: keyword.value.trim() || undefined,
        category: categoryParam(),
        page: 1,
        page_size: 100,
      });
      if (seq !== latestSeq) return; // 有更新的请求在途，丢弃本次结果
      entries.value = res.items;
      total.value = res.total;
    } finally {
      if (seq === latestSeq) loading.value = false;
    }
  }

  /**
   * 刷新分类聚合。失败时**不**抛出：新增/编辑/删除已经写库成功，
   * 只是分类下拉没刷新，不该把它报成「保存失败」。
   */
  async function refreshCategories() {
    try {
      categories.value = await api.listPasswordCategories();
    } catch {
      // 保留旧的分类列表，等下次刷新
    }
  }

  async function loadCategories() {
    categories.value = await api.listPasswordCategories();
  }

  async function create(input: CreatePasswordInput) {
    const created = await api.createPassword(input);
    // 分类集合可能变了，一起刷新
    await Promise.all([load(), refreshCategories()]);
    return created;
  }

  async function update(id: string, input: UpdatePasswordInput) {
    const updated = await api.updatePassword(id, input);
    await Promise.all([load(), refreshCategories()]);
    return updated;
  }

  async function remove(id: string) {
    await api.deletePassword(id);
    await Promise.all([load(), refreshCategories()]);
  }

  return {
    entries,
    categories,
    keyword,
    category,
    total,
    loading,
    load,
    loadCategories,
    create,
    update,
    remove,
  };
});
