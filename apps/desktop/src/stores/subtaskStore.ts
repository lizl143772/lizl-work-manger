import { defineStore } from 'pinia';
import { ref } from 'vue';
import { api } from '../lib/api';
import type { Task, TaskStatus, TaskUpdateInput } from '../types/task';

/**
 * 子任务状态。
 *
 * 子任务与主任务共用 `tasks` 表（靠 `parent_id` 区分），因此状态机、
 * 开始/完成时间与耗时口径全部复用主任务那套，这里只负责：
 * - 一次性取回所有子任务，按主任务 id 分组（避免每张卡片各查一次库）
 * - 增删改子任务后同步这份分组数据
 *
 * 注意：子任务**不联动**主任务状态 —— 全部完成也只是提示，状态仍需手动改。
 */
export const useSubtaskStore = defineStore('subtask', () => {
  /** 主任务 id → 它的子任务列表 */
  const byParent = ref<Record<string, Task[]>>({});
  const loading = ref(false);

  /** 取回全部未删除的子任务并按主任务分组 */
  async function loadAll() {
    loading.value = true;
    try {
      const list = await api.listSubtasks();
      const map: Record<string, Task[]> = {};
      for (const sub of list) {
        const pid = sub.parent_id;
        if (!pid) continue;
        if (!map[pid]) map[pid] = [];
        map[pid].push(sub);
      }
      byParent.value = map;
    } finally {
      loading.value = false;
    }
  }

  /** 某个主任务的子任务列表 */
  function of(parentId: string): Task[] {
    return byParent.value[parentId] || [];
  }

  /** 用后端返回的记录替换掉本地那一份 */
  function replace(entry: Task) {
    const list = byParent.value[entry.parent_id || ''];
    if (!list) return;
    const idx = list.findIndex(t => t.id === entry.id);
    if (idx === -1) list.push(entry);
    else list[idx] = entry;
  }

  /** 新增一个子任务 */
  async function add(parentId: string, title: string): Promise<Task> {
    const created = await api.createTask({ title, parent_id: parentId });
    if (!byParent.value[parentId]) byParent.value[parentId] = [];
    byParent.value[parentId].push(created);
    return created;
  }

  /** 切换子任务状态（后端会顺带维护 started_at / completed_at / time_spent） */
  async function setStatus(id: string, status: TaskStatus): Promise<Task> {
    const updated = await api.updateTaskStatus(id, status);
    replace(updated);
    return updated;
  }

  /** 修改子任务的时间与耗时 */
  async function updateDetails(id: string, input: TaskUpdateInput): Promise<Task> {
    const updated = await api.updateTaskDetails(id, input);
    replace(updated);
    return updated;
  }

  /** 删除子任务（后端对子任务是永久删除，不进回收站） */
  async function remove(id: string) {
    await api.deleteTask(id);
    for (const list of Object.values(byParent.value)) {
      const idx = list.findIndex(t => t.id === id);
      if (idx !== -1) list.splice(idx, 1);
    }
  }

  return {
    byParent,
    loading,
    loadAll,
    of,
    add,
    setStatus,
    updateDetails,
    remove,
  };
});
