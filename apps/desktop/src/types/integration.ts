/** 与 Rust 侧 models/integration.rs 手动保持同步的 DTO。 */

export interface RemoteLinkInfo {
  site_id: string;
  site_name: string;
  /** 站点配置的提供方（如 "zentao"）；证明禅道来源，与站点显示名无关 */
  provider: string;
  object_type: string;
  remote_id: string;
  /** 关联建立方式：imported=同步导入 / published=本地发布 / bound=手动绑定 / unknown=历史关联（不可证） */
  origin: 'imported' | 'published' | 'bound' | 'unknown';
  raw_status: string | null;
  /** todo / in_progress / paused / completed / cancelled / closed_done / closed_cancel / unknown */
  remote_state: string;
  availability: string;
  web_url: string | null;
  last_synced_at: string | null;
}

export interface SiteConfig {
  id: string;
  provider: string;
  name: string;
  base_url: string;
  profile_ref: string | null;
  account: string | null;
  display_name: string | null;
  /** 站点时区（IANA 或固定偏移），用于归一化禅道日期 */
  timezone: string;
  server_version: string | null;
  cli_version: string | null;
  capabilities: string[];
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface SyncScope {
  id: string;
  site_id: string;
  account: string;
  execution_ids: number[];
  assignment_filter: string;
  status_filter: string;
  history_days: number;
  interval_minutes: number;
  enabled: boolean;
  created_at: string;
  updated_at: string;
}

export interface CliProbe {
  available: boolean;
  version: string | null;
  binary: string | null;
  entry: string | null;
  capabilities: string[];
  error: string | null;
}

export interface IntegrationConfig {
  sites: SiteConfig[];
  scopes: SyncScope[];
  probe: CliProbe | null;
  last_error: string | null;
}

export interface SyncOutcome {
  job_id: string;
  scope_id: string;
  site_id: string;
  state: 'running' | 'succeeded' | 'partial' | 'failed';
  mode: string;
  pages_done: number;
  pages_total: number | null;
  tasks_seen: number;
  tasks_created: number;
  tasks_updated: number;
  tasks_skipped: number;
  /** 终态/快照变化但本地任务未变的条数 */
  snapshot_updates: number;
  /** 时间解析等明确警告 */
  warnings: string[];
  /** 本轮按 ID 重核数 */
  recheck_checked: number;
  /** 因预算留待后续轮次的已映射对象数 */
  recheck_pending: number;
  complete: boolean;
  last_error: string | null;
  started_at: string;
  finished_at: string | null;
  last_success_at: string | null;
  data_space_id: string;
  generation: number;
}

export interface SyncStatus {
  running: boolean;
  current_job_id: string | null;
  last_success_at: string | null;
  last_full_scan_at: string | null;
  last_error: string | null;
  last_outcome: SyncOutcome | null;
  next_poll_at: string | null;
  scope: SyncScope | null;
  site: SiteConfig | null;
}

export interface ExecutionInfo {
  id: number;
  name: string;
  project: string | null;
  status: string | null;
}

export interface OptionItem { value: string; label: string }

export interface ZenTaoContext {
  site_id: string;
  execution_id: number;
  types: OptionItem[];
  users: OptionItem[];
  stories: OptionItem[];
  modules: OptionItem[];
  required_fields: string[];
  capabilities: string[];
  warnings: string[];
  fetched_at: string;
}

export interface PublishFields {
  task_type?: string;
  assigned_to?: string;
  story_id?: number;
  module_id?: number;
  priority?: number;
  estimate_hours?: number;
  est_started?: string;
  deadline?: string;
  description?: string;
}

export interface CreateRemoteTaskPayload {
  name: string;
  execution_id: number;
  task_type?: string;
  assigned_to?: string;
  est_started?: string;
  deadline?: string;
  priority?: number;
  estimate_hours?: number;
  module_id?: number;
  story_id?: number;
  description?: string;
  parent_id?: number;
}

export interface PublishPreview {
  preview_id: string;
  preview_hash: string;
  task_id: string;
  task_revision: number;
  site_id: string;
  execution_id: number;
  expires_at: string;
  missing_fields: string[];
  warnings: string[];
  required_scope: string[];
  normalized_payload: CreateRemoteTaskPayload;
}

export interface RemoteRef {
  site_id: string;
  remote_id: string;
  web_url: string | null;
}

export interface PublishResult {
  operation_id: string;
  status: 'pending' | 'succeeded' | 'failed' | 'unknown' | 'resolved';
  task_id: string;
  remote: RemoteRef | null;
  message: string;
  next_action: string | null;
  retryable: boolean;
}

export interface BindRemoteTaskResult {
  task_id: string;
  remote: RemoteRef;
  raw_status: string | null;
  remote_state: string;
  operation_id: string | null;
}

export interface OperationInfo {
  operation_id: string;
  kind: string;
  status: string;
  task_id: string | null;
  site_id: string | null;
  remote_id: string | null;
  web_url: string | null;
  error_code: string | null;
  error_message: string | null;
  retryable: boolean;
  next_action: string | null;
  result: Record<string, unknown> | null;
  resolved_at: string | null;
  resolved_by: string | null;
  resolution_reason: string | null;
  supersedes_operation_id: string | null;
  created_at: string;
  updated_at: string;
}

export interface IntegrationSiteInput {
  name: string;
  base_url: string;
  profile_ref?: string;
  account?: string;
  display_name?: string;
  timezone?: string;
  execution_ids: number[];
  history_days?: number;
  interval_minutes?: number;
  enabled?: boolean;
}

export interface SyncInput {
  site_id?: string;
  scope_id?: string;
  mode?: 'full';
  data_space_id?: string;
  expected_generation?: number;
}

export interface PreparePublishInput {
  task_id: string;
  site_id: string;
  execution_id: number;
  fields: PublishFields;
  expected_revision?: number;
}

export interface PublishInput {
  preview_id: string;
  preview_hash: string;
  idempotency_key: string;
  data_space_id?: string;
  expected_generation?: number;
}

export interface BindRemoteTaskInput {
  task_id: string;
  site_id: string;
  remote_id: string;
  expected_revision?: number;
  operation_id?: string;
  data_space_id?: string;
  expected_generation?: number;
}

export interface McpPermissions {
  tasks_write_local: boolean;
  sync_run: boolean;
  zentao_publish: boolean;
  resolve_unknown: boolean;
}

export interface McpInstance {
  instance_id: string;
  pid: number;
  app_mode: string;
  data_space_id: string | null;
  url: string;
  enabled: boolean;
  started_at: number;
  last_seen: number;
  timeout_secs: number;
  path: string;
}

export interface McpStatus {
  enabled: boolean;
  permissions: McpPermissions;
  port: number;
  url: string;
  token_configured: boolean;
  config_path: string;
  instance_id: string;
  app_mode: string;
  timeout_secs: number;
  legacy_allow_write_migrated: boolean;
  instances: McpInstance[];
}

export interface SiteProbe {
  site_id: string;
  cli: CliProbe;
  server_contact_ok: boolean;
  execution_count: number;
  server_version: string | null;
  error: string | null;
}

export interface ResolveUnknownOperationInput {
  operation_id: string;
  data_space_id?: string;
  expected_generation?: number;
  expected_revision?: number;
  confirmed_not_created: boolean;
  reason: string;
  actor?: string;
}

export interface ResolveUnknownOperationResult {
  operation: OperationInfo;
  task_id: string;
  status: string;
  next_action: string;
}

export interface ServiceAppInfo {
  app_mode: string;
  data_space_id: string;
  generation: number;
  db_path: string;
  schema_version: number;
  version: string;
  sync: SyncStatus;
  integration: {
    site_count: number;
    linked_task_count: number;
    last_success_at: string | null;
    last_error: string | null;
  };
  mcp: {
    enabled: boolean;
    permissions: McpPermissions;
    url: string | null;
    token_configured: boolean;
    instance_id: string | null;
  };
  clone_warning: string | null;
}
