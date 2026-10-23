use serde::{Deserialize, Serialize};

use crate::models::task::de_nullable;

/// 一条密码记录。
///
/// 密码字段按用户决策以**明文**保存（与其它本地数据一致），不做加密。
/// 同一份语义在前端对应 `apps/desktop/src/types/password.ts`。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordEntry {
    pub id: String,
    /// 名称（必填）
    pub name: String,
    /// 账号
    pub username: Option<String>,
    /// 密码（明文保存）
    pub password: String,
    /// 分类（自由文本，由用户在录入时填写）
    pub category: Option<String>,
    /// 备注
    pub note: Option<String>,
    /// 地址 / 网址
    pub url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatePasswordInput {
    pub name: String,
    pub username: Option<String>,
    pub password: String,
    pub category: Option<String>,
    pub note: Option<String>,
    pub url: Option<String>,
}

/// 更新输入。
///
/// - `name` / `password`：键不传 = 不修改；传值 = 覆盖（后端仍做必填校验）
/// - `username` / `category` / `note` / `url`：三层语义
///   （键不传 = 不修改 / 显式 null = 清空 / 传值 = 写入），
///   复用 `task.rs` 里的 `de_nullable` 反序列化器。
#[derive(serde::Deserialize, Default)]
pub struct UpdatePasswordInput {
    pub name: Option<String>,
    pub password: Option<String>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub username: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub category: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub note: Option<Option<String>>,
    #[serde(default, deserialize_with = "de_nullable")]
    pub url: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PasswordQuery {
    /// 关键字，模糊匹配 name / username / category / note / url。
    /// **不匹配 password** —— 避免把密码内容暴露到搜索框里。
    pub keyword: Option<String>,
    /// 分类精确匹配；`Some("")` 表示只看未分类
    pub category: Option<String>,
    pub page: Option<u32>,
    pub page_size: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordPage {
    pub items: Vec<PasswordEntry>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
}

/// 分类聚合项（密码视图的筛选器数据源）。
///
/// 分类是自由文本，这里按已用分类聚合出「分类名 + 条数」。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordCategory {
    pub category: String,
    pub count: u64,
}
