/**
 * 禅道来源标识：把 remote 关联的真实元数据转成中文来源标签。
 *
 * 标签只依据 remote.provider / remote.origin（数据库 remote_links 的真实关联值），
 * 绝不从标题或正文推断；来源与同步可用性（availability）分开，
 * 远端不可访问时来源标签不消失。
 */
import type { RemoteLinkInfo } from '../types/integration';

/** provider → 中文产品名；provider 字段来自站点配置，是可证实的来源方。 */
function providerName(provider: string): string {
  switch (provider) {
    case 'zentao':
      return '禅道';
    default:
      return provider;
  }
}

/** 关联建立方式 → 来源标签。 */
export function remoteSourceLabel(remote: RemoteLinkInfo): string {
  const provider = providerName(remote.provider);
  switch (remote.origin) {
    case 'imported':
      return `${provider}同步`;
    case 'published':
      return `${provider}关联·本地发布`;
    case 'bound':
      return `${provider}关联·手动绑定`;
    default:
      // unknown：v13 之前的历史链接，无法证实导入/发布方向，统一表达为关联，不编造。
      return `${provider}关联`;
  }
}
