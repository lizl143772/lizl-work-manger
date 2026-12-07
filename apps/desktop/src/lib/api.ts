import { invoke } from '@tauri-apps/api/core';
import type { Task, Project, TaskPage, TaskCountsSummary, CreateTaskInput, TaskQuery, CreateProjectInput, UpdateProjectInput, TaskStatus, TaskUpdateInput, DailyActivity, TaskStats, AppInfo } from '../types/task';
import type { PasswordEntry, PasswordPage, PasswordCategory, CreatePasswordInput, UpdatePasswordInput, PasswordQuery } from '../types/password';

export const api = {
  // Tasks
  listTasks: (query: TaskQuery) => invoke<TaskPage>('list_tasks', { query }),
  /** 子任务；parentId 传空表示取全部子任务（前端在本地按主任务分组） */
  listSubtasks: (parentId?: string | null) =>
    invoke<Task[]>('list_subtasks', { parentId: parentId ?? null }),
  createTask: (input: CreateTaskInput) => invoke<Task>('create_task', { input }),
  updateTaskStatus: (taskId: string, status: TaskStatus) => invoke<Task>('update_task_status', { taskId, status }),
  updateTaskPriority: (taskId: string, priority: number) => invoke<Task>('update_task_priority', { taskId, priority }),
  updateTaskDetails: (id: string, input: TaskUpdateInput) => 
    invoke<Task>('update_task_details', { id, input }),
  moveTask: (taskId: string, projectId: string) => invoke<Task>('move_task', { taskId, projectId }),
  deleteTask: (taskId: string) => invoke<Task>('delete_task', { taskId }),
  restoreTask: (taskId: string) => invoke<Task>('restore_task', { taskId }),

  // Calendar —— 取 from~to（本地日期 YYYY-MM-DD，闭区间）内每天的活跃度汇总
  getDailyActivity: (from: string, to: string) => invoke<DailyActivity[]>('get_daily_activity', { from, to }),

  // Trash —— 回收站（仅含已软删除的任务）；pageSize 传 0 表示全量返回
  listDeletedTasks: (keyword: string | null = null, page = 1, pageSize = 0) =>
    invoke<TaskPage>('list_deleted_tasks', { keyword, page, pageSize }),
  purgeTask: (taskId: string) => invoke<void>('purge_task', { taskId }),
  purgeDeletedTasks: () => invoke<number>('purge_deleted_tasks'),
  purgeExpiredDeletedTasks: (retentionDays: number) =>
    invoke<number>('purge_expired_deleted_tasks', { retentionDays }),

  // Stats
  getTaskStats: () => invoke<TaskStats>('get_task_stats'),

  // App
  getAppInfo: () => invoke<AppInfo>('get_app_info'),
  /** 切换数据库文件，立即生效；返回切换后的应用信息 */
  setDbPath: (path: string) => invoke<AppInfo>('set_db_path', { path }),
  /** 恢复默认数据库位置 */
  resetDbPath: () => invoke<AppInfo>('reset_db_path'),

  // Projects
  listProjects: (includeArchived: boolean = false) => invoke<Project[]>('list_projects', { includeArchived }),
  createProject: (input: CreateProjectInput) => invoke<Project>('create_project', { input }),
  updateProject: (projectId: string, input: UpdateProjectInput) => invoke<Project>('update_project', { projectId, input }),
  archiveProject: (projectId: string) => invoke<Project>('archive_project', { projectId }),
  deleteProject: (projectId: string) => invoke<void>('delete_project', { projectId }),
  getTaskCounts: () => invoke<TaskCountsSummary>('get_task_counts'),

  // Passwords —— 密码条目（本地明文存储，不进任务回收站）
  listPasswords: (query: PasswordQuery) => invoke<PasswordPage>('list_passwords', { query }),
  createPassword: (input: CreatePasswordInput) => invoke<PasswordEntry>('create_password', { input }),
  updatePassword: (passwordId: string, input: UpdatePasswordInput) =>
    invoke<PasswordEntry>('update_password', { passwordId, input }),
  deletePassword: (passwordId: string) => invoke<void>('delete_password', { passwordId }),
  listPasswordCategories: () => invoke<PasswordCategory[]>('list_password_categories'),
};
