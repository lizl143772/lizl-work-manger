/**
 * 密码记录相关类型。
 *
 * 与 Rust 侧 `crates/todo-core/src/models/password.rs` 逐字段对应，
 * 改一侧必须改另一侧（见 AGENTS.md「前后端接口约定」）。
 *
 * 注意：密码在本机以**明文**保存在 SQLite 里（`password_entries` 表），
 * 搜索也刻意不覆盖 password 字段。
 */

/** 一条密码记录 */
export interface PasswordEntry {
  id: string;
  /** 名称（必填） */
  name: string;
  /** 账号 */
  username: string | null;
  /** 密码（本地明文保存） */
  password: string;
  /** 分类（自由文本，录入时填写） */
  category: string | null;
  /** 备注 */
  note: string | null;
  /** 地址 / 网址 */
  url: string | null;
  created_at: string;
  updated_at: string;
}

export interface CreatePasswordInput {
  name: string;
  username?: string | null;
  password: string;
  category?: string | null;
  note?: string | null;
  url?: string | null;
}

export interface UpdatePasswordInput {
  /** 键不传 = 不修改 */
  name?: string;
  /** 键不传 = 不修改 */
  password?: string;
  /** 键不传 = 不修改；传 null = 清空 */
  username?: string | null;
  category?: string | null;
  note?: string | null;
  url?: string | null;
}

export interface PasswordQuery {
  /** 关键字，模糊匹配名称 / 账号 / 分类 / 备注 / 地址（不匹配密码本身） */
  keyword?: string;
  /** 分类精确匹配；空串表示只看未分类 */
  category?: string;
  page?: number;
  page_size?: number;
}

export interface PasswordPage {
  items: PasswordEntry[];
  total: number;
  page: number;
  page_size: number;
}

/** 分类聚合项（筛选器的数据源） */
export interface PasswordCategory {
  category: string;
  count: number;
}

/** 分类筛选器里的「未分类」哨兵值，传给后端时会换成空串 */
export const UNCATEGORIZED = '__uncategorized__';
