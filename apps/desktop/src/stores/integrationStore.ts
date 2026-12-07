import { defineStore } from 'pinia';
import { ref, computed } from 'vue';
import { api } from '../lib/api';
import type {
  BindRemoteTaskInput, BindRemoteTaskResult, CliProbe, ExecutionInfo, IntegrationConfig,
  IntegrationSiteInput, McpPermissions, McpStatus, OperationInfo, PreparePublishInput, PublishInput,
  PublishPreview, PublishResult, ResolveUnknownOperationInput, ResolveUnknownOperationResult,
  ServiceAppInfo, SiteConfig, SiteProbe, SyncInput, SyncOutcome, SyncStatus, ZenTaoContext,
} from '../types/integration';

/**
 * 禅道同步 / 发布 / 应用 MCP 的前端状态。
 *
 * 领域逻辑全在 Rust 服务：这里只负责读取配置、发起操作和展示结果；
 * 不在前端复制状态映射、幂等或分页规则。
 */
export const useIntegrationStore = defineStore('integration', () => {
  const config = ref<IntegrationConfig | null>(null);
  const syncStatus = ref<SyncStatus | null>(null);
  const operations = ref<OperationInfo[]>([]);
  const mcpStatus = ref<McpStatus | null>(null);
  const serviceInfo = ref<ServiceAppInfo | null>(null);
  const probe = ref<CliProbe | null>(null);
  const loading = ref(false);
  const syncing = ref(false);
  const lastError = ref<string | null>(null);

  const sites = computed(() => config.value?.sites ?? []);
  const scopes = computed(() => config.value?.scopes ?? []);
  const defaultSite = computed(() => sites.value.find(s => s.enabled) ?? sites.value[0] ?? null);
  const defaultScope = computed(() => {
    const site = defaultSite.value;
    if (!site) return scopes.value[0] ?? null;
    return scopes.value.find(s => s.site_id === site.id) ?? scopes.value[0] ?? null;
  });

  async function loadConfig() {
    loading.value = true;
    lastError.value = null;
    try {
      config.value = await api.getIntegrationConfig();
    } catch (e: any) {
      lastError.value = e?.message || '读取集成配置失败';
      throw e;
    } finally {
      loading.value = false;
    }
  }

  async function loadStatus() {
    try {
      syncStatus.value = await api.getSyncStatus();
    } catch (e: any) {
      lastError.value = e?.message || '读取同步状态失败';
    }
  }

  async function loadOperations() {
    try {
      operations.value = await api.listOperations(100);
    } catch (e: any) {
      lastError.value = e?.message || '读取操作记录失败';
    }
  }

  async function loadMcp() {
    try {
      mcpStatus.value = await api.getMcpStatus();
    } catch (e: any) {
      lastError.value = e?.message || '读取 MCP 状态失败';
    }
  }

  async function loadServiceInfo() {
    try {
      serviceInfo.value = await api.getServiceAppInfo();
    } catch {
      serviceInfo.value = null;
    }
  }

  async function loadAll() {
    await Promise.all([loadConfig(), loadStatus(), loadOperations(), loadMcp(), loadServiceInfo()]);
  }

  async function probeCli() {
    probe.value = await api.probeZentaoCli();
    return probe.value;
  }

  async function probeSite(siteId: string): Promise<SiteProbe> {
    return api.probeIntegrationSite(siteId);
  }

  async function saveSite(input: IntegrationSiteInput, siteId?: string): Promise<SiteConfig> {
    const site = siteId
      ? await api.updateIntegrationSite(siteId, input)
      : await api.createIntegrationSite(input);
    await loadConfig();
    return site;
  }

  async function deleteSite(siteId: string) {
    await api.deleteIntegrationSite(siteId);
    await loadConfig();
  }

  async function listExecutions(siteId: string): Promise<ExecutionInfo[]> {
    return api.listZentaoExecutions(siteId);
  }

  async function getContext(siteId: string, executionId: number): Promise<ZenTaoContext> {
    return api.getZentaoContext(siteId, executionId);
  }

  async function runSync(input: SyncInput = { mode: 'full' }): Promise<SyncOutcome> {
    syncing.value = true;
    lastError.value = null;
    try {
      const outcome = await api.runSync(input);
      await Promise.all([loadStatus(), loadOperations(), loadServiceInfo()]);
      return outcome;
    } catch (e: any) {
      lastError.value = e?.message || '同步失败';
      await loadStatus();
      throw e;
    } finally {
      syncing.value = false;
    }
  }

  async function preparePublish(input: PreparePublishInput): Promise<PublishPreview> {
    return api.preparePublish(input);
  }

  async function publishTask(input: PublishInput): Promise<PublishResult> {
    const result = await api.publishTask(input);
    await Promise.all([loadOperations(), loadServiceInfo()]);
    return result;
  }

  async function bindRemoteTask(input: BindRemoteTaskInput): Promise<BindRemoteTaskResult> {
    const result = await api.bindRemoteTask(input);
    await Promise.all([loadOperations(), loadServiceInfo()]);
    return result;
  }

  async function refreshOperation(operationId: string): Promise<OperationInfo | null> {
    const op = await api.getOperation(operationId);
    await loadOperations();
    return op;
  }

  async function resolveUnknown(input: ResolveUnknownOperationInput): Promise<ResolveUnknownOperationResult> {
    const result = await api.resolveUnknownOperation(input);
    await Promise.all([loadOperations(), loadServiceInfo()]);
    return result;
  }

  async function setMcp(
    enabled: boolean,
    permissions: McpPermissions,
    timeoutSecs?: number,
  ) {
    mcpStatus.value = await api.setMcpConfig(enabled, permissions, timeoutSecs);
    await loadServiceInfo();
  }

  return {
    config,
    syncStatus,
    operations,
    mcpStatus,
    serviceInfo,
    probe,
    loading,
    syncing,
    lastError,
    sites,
    scopes,
    defaultSite,
    defaultScope,
    loadConfig,
    loadStatus,
    loadOperations,
    loadMcp,
    loadServiceInfo,
    loadAll,
    probeCli,
    probeSite,
    saveSite,
    deleteSite,
    listExecutions,
    getContext,
    runSync,
    preparePublish,
    publishTask,
    bindRemoteTask,
    resolveUnknown,
    refreshOperation,
    setMcp,
  };
});
