import { invoke } from '@tauri-apps/api/core';
import type { Task, Project, TaskPage, TaskCountsSummary, CreateTaskInput, TaskQuery, CreateProjectInput, UpdateProjectInput, TaskStatus, TaskUpdateInput, DailyActivity, TaskStats, AppInfo, TaskContentView, TaskAttachmentImage, AgentInfo, TaskActivity } from '../types/task';
import type { PasswordEntry, PasswordPage, PasswordCategory, CreatePasswordInput, UpdatePasswordInput, PasswordQuery } from '../types/password';
import type {
  BindRemoteTaskInput, BindRemoteTaskResult, CliProbe, ExecutionInfo, IntegrationConfig,
  IntegrationSiteInput, McpPermissions, McpStatus, OperationInfo, PreparePublishInput, PublishInput,
  PublishPreview, PublishResult, ResolveUnknownOperationInput, ResolveUnknownOperationResult,
  ServiceAppInfo, SiteConfig, SiteProbe, SyncInput, SyncOutcome, SyncStatus, ZenTaoContext,
} from '../types/integration';

export const api = {
  // Tasks
  listTasks: (query: TaskQuery) => invoke<TaskPage>('list_tasks', { query }),
  /** 子任务；parentId 传空表示取全部子任务（前端在本地按主任务分组） */
  listSubtasks: (parentId?: string | null) =>
    invoke<Task[]>('list_subtasks', { parentId: parentId ?? null }),
  /** 任务全量详情（含正文与附件；列表只返回摘要） */
  getTask: (taskId: string) => invoke<Task>('get_task', { taskId }),
  /** 统一内容视图：干净 Markdown + 结构化附件元数据（与 MCP 同源） */
  getTaskContent: (taskId: string, includeRaw = false) =>
    invoke<TaskContentView>('get_task_content', { taskId, includeRaw }),
  /** 采用远端保真正文（仅在用户显式确认后） */
  adoptRemoteContent: (taskId: string, expectedRevision?: number) =>
    invoke<Task>('adopt_remote_content', { taskId, expectedRevision }),
  /** 按需读取禅道站内图片（受控下载/缓存）；返回 base64 由页面转 Blob URL */
  getTaskAttachment: (taskId: string, attachmentId: string, maxBytes?: number) =>
    invoke<TaskAttachmentImage>('get_task_attachment', { taskId, attachmentId, maxBytes: maxBytes ?? null }),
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
  /** 切换数据库文件，立即生效；克隆库需显式 allowCloneNewIdentity */
  setDbPath: (path: string, allowCloneNewIdentity = false) =>
    invoke<AppInfo>('set_db_path', { path, allowCloneNewIdentity }),
  /** 恢复默认数据库位置 */
  resetDbPath: () => invoke<AppInfo>('reset_db_path'),
  /** 用户明确确认为克隆库生成新身份 */
  regenerateSpaceIdentity: () => invoke<AppInfo>('regenerate_space_identity'),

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

  // 禅道集成
  getIntegrationConfig: () => invoke<IntegrationConfig>('get_integration_config'),
  probeZentaoCli: () => invoke<CliProbe>('probe_zentao_cli'),
  probeIntegrationSite: (siteId: string) =>
    invoke<SiteProbe>('probe_integration_site', { siteId }),
  createIntegrationSite: (input: IntegrationSiteInput) =>
    invoke<SiteConfig>('create_integration_site', { input }),
  updateIntegrationSite: (siteId: string, input: IntegrationSiteInput) =>
    invoke<SiteConfig>('update_integration_site', { siteId, input }),
  deleteIntegrationSite: (siteId: string) => invoke<void>('delete_integration_site', { siteId }),
  listZentaoExecutions: (siteId: string) =>
    invoke<ExecutionInfo[]>('list_zentao_executions', { siteId }),
  getZentaoContext: (siteId: string, executionId: number) =>
    invoke<ZenTaoContext>('get_zentao_context', { siteId, executionId }),

  // 同步
  runSync: (input: SyncInput) => invoke<SyncOutcome>('run_sync', { input }),
  getSyncStatus: () => invoke<SyncStatus>('get_sync_status'),

  // 发布
  preparePublish: (input: PreparePublishInput) =>
    invoke<PublishPreview>('prepare_publish', { input }),
  publishTask: (input: PublishInput) => invoke<PublishResult>('publish_task', { input }),
  bindRemoteTask: (input: BindRemoteTaskInput) =>
    invoke<BindRemoteTaskResult>('bind_remote_task', { input }),
  listOperations: (limit = 50) => invoke<OperationInfo[]>('list_operations', { limit }),
  getOperation: (operationId: string) =>
    invoke<OperationInfo | null>('get_operation', { operationId }),
  resolveUnknownOperation: (input: ResolveUnknownOperationInput) =>
    invoke<ResolveUnknownOperationResult>('resolve_unknown_operation', { input }),
  getServiceAppInfo: () => invoke<ServiceAppInfo>('get_service_app_info'),

  // MCP
  getMcpStatus: () => invoke<McpStatus>('get_mcp_status'),
  setMcpConfig: (enabled: boolean, permissions: McpPermissions, timeoutSecs?: number) =>
    invoke<McpStatus>('set_mcp_config', { enabled, permissions, timeoutSecs }),
  /** 用系统浏览器打开 http/https 链接（禅道任务页） */
  openExternalUrl: (url: string) => invoke<void>('open_external_url', { url }),

  // Agent 看板与我的待办
  listAgents: () => invoke<AgentInfo[]>('list_agents'),
  listTaskActivities: (taskId: string, limit?: number) =>
    invoke<TaskActivity[]>('list_task_activities', { taskId, limit }),
  listAgentActivities: (agent: string, limit?: number) =>
    invoke<TaskActivity[]>('list_agent_activities', { agent, limit }),
  listMyTodoTasks: () => invoke<Task[]>('list_my_todo_tasks'),
};
