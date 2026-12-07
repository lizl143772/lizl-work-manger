# AGENTS.md

本文件面向 AI 编码代理，介绍本项目的架构、构建方式与开发约定。阅读本文件前不需要了解项目的任何背景。

## 项目概览

**lizl-work-manager（lizl 待办管理）**：一款基于 **Tauri 2 + Vue 3 + Rust + SQLite** 的 Windows 桌面待办事项管理应用，数据完全本地化（SQLite，WAL 模式），无云端依赖、离线可用。

主要功能（详见 `README.md` 与截图 `docs/screenshot.png`）：

- 任务管理：待办聚合列表、状态页签（全部/未开始/进行中）、优先级循环切换（无/低/中/高）、右键菜单、Vditor 所见即所得 Markdown 笔记、Ctrl+V 粘贴图片附件、时间规划与自动耗时计算、删除后 5 秒内可撤销
- **任务详情抽屉**：点击任务卡片从**右侧**滑出抽屉（540px，带遮罩，Esc / 点遮罩关闭），内含标题、状态、优先级、项目、时间、描述（**阅读/编辑双模式**：阅读态渲染安全 HTML 与禅道图片占位卡片；编辑态 Vditor 只编辑 Markdown）与子任务管理
- **统一内容模型**：同步任务正文显式声明 `html/markdown/plain/unknown`，后端派生干净 Markdown；前端用 DOMPurify 清洗后渲染，禅道站内图片显示为占位徽标/卡片（需登录查看），不再裂图或泄漏裸 HTML；页面与 AI（MCP）看到同一份正文口径
- **子任务**：抽屉内可直接快捷添加子任务（回车确认、可连续录入），子任务独立记录开始/完成时间与耗时；**子任务全部完成不会自动改主任务状态**，需手动修改，只作提示
- 多视图：任务列表、**日历视图**（按天聚合创建/完成活跃度）、**回收站**（软删除任务管理，支持按保留期自动清理）、**统计视图**、**设置视图**、**密码管理**、已完成列表
- 密码管理：独立的「密码」视图，把账号密码当备忘录记录（名称 / 账号 / 密码 / 分类 / 备注 / 地址），支持关键字搜索、分类筛选、密码显示隐藏与一键复制；**密码在本机以明文保存在 SQLite 里**
- 项目管理：8 种图标 × 7 种颜色，右键编辑/删除（任务自动移回收件箱），侧栏实时未完成任务数
- 窗口框架：无边框窗口 + 自定义标题栏、窗口置顶（状态持久化）、380×560 桌面小窗模式（尺寸可在设置页自定义）

## 技术栈

| 层 | 技术 |
|---|---|
| 前端 | Vue 3（`<script setup lang="ts">` SFC）+ TypeScript + Vite + Pinia + Tailwind CSS 4 + Vditor + marked + DOMPurify + lucide-vue-next |
| 桌面端 | Tauri 2（含 `tauri-plugin-shell`、`tauri-plugin-dialog`） |
| 后端 | Rust（独立 crate `todo-core`，2021 edition；含同步/发布领域服务与禅道 CLI 适配器） |
| 应用 MCP | `wm-mcp`（JSON-RPC / Streamable HTTP / 工具）+ `work-manager-mcp`（stdio 桥，不打开数据库） |
| 数据库 | SQLite（rusqlite 0.31 bundled，WAL 模式，外键开启，busy_timeout 5000ms） |
| 包管理 | pnpm（pnpm-workspace，`apps/*`）+ Cargo workspace（`crates/todo-core`、`crates/wm-mcp`、`crates/work-manager-mcp`、`src-tauri`） |

## 仓库结构

```
├── Cargo.toml               # Cargo workspace 根（members: crates/todo-core, crates/wm-mcp,
│                            # crates/work-manager-mcp, src-tauri）
├── package.json             # pnpm 根，脚本: dev/build/tauri（均指向 tauri CLI）
├── pnpm-workspace.yaml      # packages: apps/*（含一条占位性质的 allowBuilds 配置）
├── apps/desktop/            # Vue 3 前端（package name: "desktop"）
│   └── src/
│       ├── App.vue, main.ts, style.css
│       ├── components/      # Sidebar, TaskList, TaskItem, QuickInput, MiniMode, TitleBar,
│       │                    # GlobalOverlays, CalendarView, TrashView, StatsView, SettingsView,
│       │                    # PasswordView, PasswordEditDialog, SubtaskSection, TaskTimeModal,
│       │                    # TaskDetailDrawer, DateRangePicker, SyncView, PublishTaskDialog,
│       │                    # IntegrationSettings, McpSettings（HelloWorld.vue 为脚手架遗留）
│       ├── stores/          # Pinia：taskStore.ts, projectStore.ts, uiStore.ts, settingsStore.ts,
│       │                    # passwordStore.ts, subtaskStore.ts, integrationStore.ts
│       ├── lib/             # api.ts（Tauri invoke 封装）、window.ts（置顶/小窗模式）、duration.ts（耗时格式化）、
│       │                    # contentRender.ts（安全 Markdown 渲染 + DOMPurify + 禅道图片占位）
│       └── types/           # task.ts（与 Rust models/task.rs 对应）、password.ts、integration.ts
│                            # + 日期范围/排序等前端常量
├── crates/todo-core/        # Rust 核心库（无 Tauri 依赖，可独立实例化 Database）
│   └── src/
│       ├── lib.rs           # 公共导出
│       ├── error.rs         # TodoError：DatabaseError/ValidationError/NotFound/Conflict/StaleRevision
│       ├── models/          # task.rs, project.rs, password.rs, integration.rs（站点/同步/发布 DTO）
│       ├── integrations/    # ZenTaoAdapter 端口 + CliZenTaoAdapter（固定 argv）+ fake 适配器
│       ├── services/        # WorkManagerService：数据空间快照、同步、发布、游标、统一内容模型
│       │                    # （services/content.rs：正文格式/指纹、HTML→Markdown、禅道图片解析）
│       └── storage/
│           ├── db.rs        # Database 结构体，封装任务/项目/密码 SQL
│           ├── integration.rs # 集成表：站点/范围/远端链接/快照/作业/outbox/操作
│           └── schema.rs    # 版本化迁移（schema_migrations 表，当前 version 16）
├── crates/wm-mcp/           # 应用 MCP：协议、工具定义、loopback HTTP（Bearer/Host/Origin）
├── crates/work-manager-mcp/ # stdio 桥：读取 mcp.json 转发到 loopback，不打开 SQLite
├── src-tauri/               # Tauri 壳（package name: "lizl-work-manager"）
│   ├── src/lib.rs           # run()：初始化 WorkManagerService + MCP loopback + 同步调度；
│   │                        # AppState { service, startup_notice, mcp, mcp_shutdown }
│   ├── src/config.rs        # 数据库位置配置：读写 app_config_dir/db_path.txt
│   ├── src/mcp_settings.rs  # MCP 启停/写权限/token/端口：app_config_dir/mcp.json
│   ├── src/commands/        # task_cmd, project_cmd, app_cmd, password_cmd,
│   │                        # integration_cmd（集成/同步/发布/MCP 设置）
│   ├── capabilities/default.json  # 主窗口权限（窗口控制、shell、dialog 等）
│   └── tauri.conf.json      # 无边框窗口（decorations: false），1000x700（最小 800x600），
│                            # identifier com.lizl.workmanager；打包只出 NSIS 安装包
├── data/                    # SQLite 数据文件（tasks.db 生产 / tasks.dev.db 开发，git 忽略）
└── docs/screenshot.png
```

## 构建与运行命令

```bash
# 安装依赖
pnpm install

# 开发模式（自动启动 Vite dev server :5173 和 Tauri 窗口）
pnpm tauri dev          # 或 pnpm dev

# 仅前端构建（先跑 vue-tsc -b 类型检查，再 vite build）
pnpm --dir apps/desktop build

# 打包发布（只出 NSIS 安装包，产物在 src-tauri/target/release/bundle/nsis/）
pnpm tauri build

# Rust 侧检查
cargo check             # workspace 根目录
cargo build
```

注意：
- 修改 `tauri.conf.json` 或 `capabilities/` 权限文件后，必须**完全重启** `pnpm tauri dev` 才会生效（热更新不会重载）。
- `apps/desktop` 的 `build` 脚本会先跑 `vue-tsc -b`，因此构建即类型检查。项目没有配置 ESLint/Prettier。
- `tauri.conf.json` 的 `beforeDevCommand`/`beforeBuildCommand` 已配置为自动执行前端 dev/build，无需手动另起 Vite。

## 运行时架构

- **进程模型**：Tauri 2 单进程模型 —— WebView 渲染前端，Rust 侧通过 `invoke` 命令处理业务。
- **状态管理**：`AppState { service: Arc<WorkManagerService>, startup_notice, mcp, mcp_shutdown }`。页面命令、同步、发布与应用 MCP 共用同一个 Rust 领域服务；`WorkManagerService` 内部用 `Mutex<DataSpace { db, path, space_id, generation, schema_version }>` 保证一次读取拿到一致快照，网络调用（禅道 CLI）绝不持有该锁。
- **数据空间与切库**：`set_db_path` 先打开新库再整体替换并递增 generation；在途同步/发布提交前复核 generation，不匹配返回 `DATA_SPACE_CHANGED`，不会把旧请求结果写进新库。
- **应用 MCP**：Tauri setup 启动 `wm-mcp` 的 loopback Streamable HTTP（默认 127.0.0.1:47831，占用时回落），要求 Bearer token 并校验 Host/Origin、无效 `MCP-Protocol-Version` 返回 400。写权限按 `tasks_write_local` / `sync_run` / `zentao_publish` / `resolve_unknown` 四项分开，默认全关，服务端每次工具调用校验；写工具必须携带 `data_space_id` + `expected_generation`。`work-manager-mcp` 是 stdio 桥，只转发到 loopback、不单独打开 SQLite；实例文件在 `app_config_dir/mcp-instances/<id>.json`，`mcp.json` 只是索引，多实例时桥必须用 `WM_MCP_INSTANCE`/`WM_MCP_CONFIG` 明确选择。token 在 `mcp-token.txt`，不写日志、不在界面显示明文。
- **克隆库检测**：`space-registry.json` 记录 space_id↔路径。启动/切库在 `Database::new` 之前用只读 immutable 连接检查身份；克隆/不可确认默认拒绝且不改目标字节、schema、`-wal/-shm`，启动失败回落安全库。显式生成新身份在同一事务迁移 `publish_outbox`/`idempotency_keys`/`sync_jobs` 的空间引用；sending/running 在途作业拒绝重置。
- **同步抓取口径**：按所选执行 `task list --browse-type all` 全状态分页，新导入按 assignedTo/openedBy/finishedBy/closedBy/canceledBy 做本人身份过滤；每轮再对已映射远端 ID 做 GET 重核，按 `last_rechecked_at` 公平轮转（默认预算 500，页面本轮已观察对象跳过），权限/404 标记 inaccessible + partial，不删本地。禅道日期按站点时区（默认 Asia/Shanghai）归一化为 UTC，解析失败写警告。完成统计/日历/计数/已完成列表统一排除远端 cancelled/closed_cancel/unknown 的已映射任务。
- **同步调度**：setup 启动一个后台线程，启动 5 秒后补拉，之后按范围 `interval_minutes`（默认 5 分钟）轮询；失败指数退避（上限 30 分钟），同一时间只有一个同步作业。关闭应用后不保证同步。
- **数据库路径**：可由用户在设置页自选，优先级为「用户选择 > 默认位置」。
  - 用户选择的路径持久化在应用配置目录的 `db_path.txt`（`src-tauri/src/config.rs` 管理），启动时读取；配置指向的文件已不存在时回落到默认位置，并在设置页提示。
  - 默认位置：开发（`debug_assertions`）为 `../data/tasks.dev.db`（相对 src-tauri 工作目录，即仓库根 `data/tasks.dev.db`）；发布为 `app_data_dir()/data/tasks.db`。
  - 切换是**运行期生效**的：`set_db_path` 先试开新库（打不开就报错、当前连接不动），成功后再写配置并替换 `AppState.db` 里的连接；前端拿到结果要整体重拉一遍数据。
- **数据库迁移**：`storage/schema.rs` 用 `schema_migrations` 表做线性版本迁移（当前到 **version 16**：v2 attachments、v3 time_spent、v4 完成时间索引、v5 回收站索引、v6 started_at、v7 历史数据回填、v8 password_entries 表、v9 tasks.parent_id 子任务、v10 禅道集成表 + tasks.revision/personal_note + data_space_meta、v11 站点时区 + unknown 解除审计字段 + sync_jobs 快照/警告、v12 重核轮转/诊断字段、v13 remote_links.origin 来源标识、v14 tasks.content_format/raw_remote_html/content_hash/last_synced_desc_hash/remote_desc_conflict 统一内容模型、v15 remote_file_cache 远端图片缓存元数据、v16 remote_file_cache.principal_key/principal_account 缓存主体绑定）。v13 历史值 NULL 展示为 unknown，仅按 succeeded 发布 outbox 回填可证实的 published；v14 存量 `content_format` 由 `Database::backfill_content_metadata`（Rust，迁移后、可重复运行）按「无链接=markdown / 与快照 desc 完全一致=html / 否则 unknown」安全回填，**绝不一刀切 html**。新增 schema 变更时追加一个 `if version < N { ... }` 块，不要修改已有块。
- **统一内容模型（v14）**：`description` 是唯一的「当前编辑基准」；`content_format` 显式声明其真实格式（`html`/`markdown`/`plain`/`unknown`），`raw_remote_html` 保存远端保真 HTML，`content_hash` 是 `(content_format, description)` 的 SHA-256，`last_synced_desc_hash` 记录上次从远端落地时的指纹，`remote_desc_conflict` 标记「远端正文变化但本地也编辑过」。派生视图（`normalized_markdown`）严格按需从 `(content_format, description, site_id, base_url)` 计算，**不回写 `description`**；如做缓存必须以 `(content_hash, converter_version)` 校验失效（当前 `CONVERTER_VERSION=1`，MVP 不落缓存）。
  - 同步写入口径：新导入写 `html` + raw + 双指纹；远端 desc 未变完全不动本地正文；远端变化且本地未编辑才采用；远端变化且本地已编辑只更新 raw 并置冲突，绝不静默覆盖。本地保存（页面/MCP）显式写 `markdown`（或 `plain`）并重算指纹；**本地写拒绝 `html`**。
  - HTML 解析使用 `dom_query`（html5ever）+ `sha2`，必须覆盖真实探测到的三种禅道图片形态（`{N.ext}`+alt、外包 `<a>`、已展开 `src`），统一改写为 `![附件 #N](zentao-file://<site_id>/N.ext)`；解析不出 fileID 的站内图保留明确占位，外站图保留标准 Markdown 并标记 `external`，**绝不静默删图、不用正则硬拼 HTML**。
  - 发布方向：`prepare_publish` 在预览阶段把本地 `markdown`/`plain` 正文转换为基础安全 HTML 后写入 `normalized_payload` 并给出 warning，预览看到的就是实际发给禅道 `--desc` 的内容；预览/幂等/权限链路不变。

- **受控远端图片读取（v16，item114）**：站内图片唯一入口是 `WorkManagerService::fetch_task_attachment(task_id, attachment_id, max_bytes?)`（页面命令 `get_task_attachment`、MCP `wm_get_attachment` 与 `resources/read` 共用）——只接受某任务内容视图里真实存在的 `source=zentao` 附件，**不接受任意 URL/路径或裸 fileID**。真实下载走官方 API v2 `GET <site>/api.php/v2/files/<fileID>/download`，回源校验走同前缀 `GET <site>/api.php/v2/files/<fileID>` + `Token` 请求头；Web 端 `index.php?m=file...` 即使带 Token 也会 302，不得使用。凭据只由官方 `zentao-api` SDK 的 profile provider（`ZentaoClient.fromProfile`，`activate:false`）在 `crates/todo-core/src/integrations/zentao_file_helper.mjs` 子进程中取得，token 不进入 Rust 进程、不写日志/正文/MCP 配置；脚本经 stdin 传入，不落地临时脚本。
  - **profile→站点绑定**：站点身份一律复用官方 `normalizeSiteUrl`（scheme/host/port/basePath 完整匹配）；显式完整 key、简写 account、byServer、默认选择都要匹配站点完整身份。候选歧义直接拒绝，不 `find`/`first` 猜测；显式 profile_ref 属于其他站点、account 冲突、无匹配 profile 都直接失败，不回退到其他账号。选定 profile 后再构造固定 API 路径，并在附加 Token 前断言目标 URL 属于该 profile 站点；内网私有 IP 可用但不豁免匹配。
  - **每次交付前回源校验（默认 fail-closed）**：即使缓存命中，也先用当前登录主体请求文件元数据；元数据 200 后必须能证明 `objectType=task && objectID == 当前远端任务 ID`（内联图片的 `files` 为空不影响，因为归属取自元数据）。401/403/404/不可信元数据会使相关缓存记录与文件失效；网络失败返回 `REMOTE_UNAVAILABLE` 且**不交付旧字节**。元数据只白名单提取 id/title/extension/objectType/objectID，绝不读取/持久化远端 `size`（服务器路径）。
  - 安全闸门：只向已配置且启用的站点发起固定路径请求；`redirect:'manual'` 不跟随重定向；流式读取在 2 MiB 默认/5 MiB 硬上限处中止；按文件魔数（PNG/JPEG/GIF/WebP/BMP）判定类型，HTML/SVG/文本/JSON 拒绝；声明 `image/*` 与魔数不一致也拒绝。业务失败返回 `AUTH_REQUIRED`/`FORBIDDEN`/`NOT_FOUND`/`TOO_LARGE`/`UNSUPPORTED_MEDIA_TYPE`/`REMOTE_UNAVAILABLE`/`SITE_CHANGED`/`DATA_SPACE_CHANGED`，不伪装成协议断线。
  - 缓存：`remote_file_cache` 元数据 + `<app_cache>/remote-files[-dev]/<space_id>/<site_id>/` 不透明文件；按站点/数据空间隔离，原子写 + SHA-256，默认 7 天有效、总容量 64 MiB（有效期只表示新鲜度，不跳过回源校验）。缓存记录绑定 `principal_key`（`account@normalizedServer`，不含 token）；登录主体变化时旧缓存不得直接返回，按新主体重新下载并刷新绑定。站点停用/改址/删除/换账号时递增进程内站点版本并清理缓存；网络调用不持数据库锁，写缓存与交付前在锁内复核 generation、站点版本与 `enabled/base_url/account/profile_ref`，切库/站点变化在途结果不写库也不交付。清理时按记录白名单扫描孤儿缓存文件（跳过符号链接/非缓存命名）。
  - `wm_get_task`/`wm_list_tasks` 仍然只给元数据、不含 base64；`read_state` 为 `cached` 或 `downloadable`，只有 `wm_get_attachment`/`resources/read` 才返回图片字节。未登录提示使用 `zentao auth login --server <站点地址>`（默认不切换当前账号；确需切换再加 `--select`）。本轮不做 OCR、不做附件上传。

- **子任务（`tasks.parent_id`）**：子任务**复用 `tasks` 表**，靠自关联的 `parent_id` 区分（`ON DELETE CASCADE`），因此状态机、开始/完成时间与耗时口径全部与主任务同一套逻辑，不存在第二份实现。只允许一层嵌套（子任务不能再有子任务）。项目继承父任务；换项目时子任务跟着走。
  - **状态不联动**：子任务全部完成**不会**自动把主任务标记完成，只在卡片上给提示，由用户手动改主任务状态。
  - **不参与全局聚合**：任务列表、侧栏计数、日历、统计都只统计顶层任务（`parent_id IS NULL`），子任务是主任务的展开明细。
  - **回收站只管顶层任务**：删除主任务是软删除并连带软删除子任务，恢复时连带恢复；删除子任务则是**永久删除**（软删除的子任务在回收站里看不到也恢复不了，等于丢数据）。
- **软删除与回收站**：任务删除是软删除（`deleted_at` 时间戳）。回收站支持恢复（`restore_task`）、单条/全部彻底清除（`purge_task` / `purge_deleted_tasks`）、按保留天数清理过期任务（`purge_expired_deleted_tasks`，应用启动时按设置自动执行，0 = 永久保留）。
- **密码条目（`password_entries` 表）**：与任务完全独立的表，**不进任务回收站**，删除即硬删除（不可恢复）。分类是自由文本，筛选器的数据来自 `list_password_categories` 的 `GROUP BY` 聚合。密码字段**明文保存**（用户明确选择），因此搜索刻意**不覆盖 password**，只匹配 name / username / category / note / url。密码的显示/隐藏状态只存在前端组件内存里，不落盘。
- **耗时口径**：`started_at` 在任务首次进入「进行中」时自动打点；完成时由「起点（优先 started_at，其次 due_date）→ completed_at」推导 `time_spent`（分钟）。前端展示耗时优先用时间戳现算（秒级），算不出来才退回分钟数（见 `lib/duration.ts`）。
- **时间戳格式**：库中时间戳为 RFC3339 UTC，但格式不统一（Rust 侧写 `+00:00` 纳秒精度，前端回写 `Z` 毫秒精度），解析用 `parse_from_rfc3339`，比较时注意边界处理（`types/task.ts` 的 `localDayBounds` 有详细说明）。
- **默认项目**：首次启动自动创建收件箱（inbox，`is_default = 1`，数据库用部分唯一索引保证只有一个默认项目；活动项目名也有大小写不敏感的唯一索引）。删除项目时任务自动移回收件箱。
- **应用设置**：前端偏好（时间范围、侧栏 Tab、日历口径、置顶、小窗尺寸、回收站保留天数等）统一存 localStorage 单一键 `workmanager.settings`，`settingsStore.ts` 负责对历史遗留的分散键做一次性迁移。

## 前后端接口约定

- 前端所有后端调用集中在 `apps/desktop/src/lib/api.ts`，通过 `@tauri-apps/api/core` 的 `invoke` 调用；命令参数名用 camelCase（如 `taskId`、`includeArchived`、`retentionDays`），对应 Rust 参数的 snake_case（Tauri 自动转换）。
- TypeScript 类型需与 Rust 模型（`crates/todo-core/src/models/`）**手动保持同步** —— 改一侧必须改另一侧。类型**按域分文件**：`apps/desktop/src/types/task.ts` ↔ `models/task.rs`、`apps/desktop/src/types/password.ts` ↔ `models/password.rs`。
- `TaskStatus` 在 Rust 中 `serde(rename_all = "snake_case")`，序列化值为 `'todo' | 'in_progress' | 'completed'`；但 `update_task_status` 命令接收 `String` 并在 Rust 侧 `FromStr` 解析。
- 错误传递：Rust 侧 `TodoError` 在 `src-tauri/src/commands/mod.rs` 转为 `CommandError { code, message }`（code 为 `VALIDATION_ERROR` / `NOT_FOUND` / `CONFLICT` / `STORAGE_ERROR`），以结构化对象 reject 到前端 Promise。
- `priority` 是 0–3 的整数（0=无, 1=低, 2=中, 3=高），数据库有 CHECK 约束；`title` 有 1–500 字符的 CHECK 约束。
- `list_tasks` 接收 `TaskQuery`（项目、状态、创建/完成时间区间、关键字、排序白名单字段、分页），返回 `TaskPage`；统计/日历类接口：`get_task_stats`（当前存量聚合）、`get_daily_activity`（按本地时区自然日聚合，每天最多附带 10 条任务摘要）。时间相关指标由前端基于 `get_daily_activity` 计算，后端不重复实现区间统计。
- **子任务相关命令**：`list_subtasks(parent_id: Option<String>)`（`parent_id` 传空表示返回全部子任务，前端一次性取回后本地按主任务分组，避免每张卡片各查一次库）；`create_task` 的 `CreateTaskInput.parent_id` 传了即创建子任务（自动继承父任务项目）。其余状态/时间/优先级接口对子任务直接可用，无需另开命令。
- `update_task_details` 的可空字段（description/attachments/due_date/completed_at/started_at/time_spent）是三层语义：键不传 = 不修改，显式传 `null` = 清空，传值 = 写入。Rust 侧用 `Option<Option<T>>` + 自定义反序列化器区分（见 `models/task.rs` 的 `de_nullable`），新增可空字段时沿用同一写法。密码模块的 `UpdatePasswordInput`（username/category/note/url）沿用同一套语义，复用同一个 `de_nullable`（全 crate 只有 `models/task.rs` 一份实现）。
- 回收站列表查询不取 `attachments` 列（base64 图片可能几百 KB），见 `db.rs` 的 `TASK_COLUMNS_WITHOUT_ATTACHMENTS`；`list_deleted_tasks` 的 `page_size` 传 0 表示不分页全量返回（前端回收站即如此调用）。
- **密码相关命令**（`commands/password_cmd.rs`）：`list_passwords`（`PasswordQuery`：keyword / category / 分页）、`create_password`、`update_password`（参数名 `passwordId`）、`delete_password`、`list_password_categories`。`PasswordQuery.category` 传空串表示「只看未分类」；前端用 `types/password.ts` 的 `UNCATEGORIZED` 哨兵值表示未分类，发给后端前换成空串。密码条目的列清单统一用 `db.rs` 的 `PASSWORD_COLUMNS` 常量，新增字段只改该常量并对齐 `map_password` 的索引。
- **应用/数据库相关命令**（`commands/app_cmd.rs`）：`get_app_info`（返回当前库路径、默认位置、版本、schema 版本、启动提示）、`set_db_path`（参数 `path`，切库并立即生效）、`reset_db_path`（切回默认位置）。前端选文件用 `@tauri-apps/plugin-dialog` 的 `open()`（需要在 `capabilities/default.json` 里开 `dialog:default`）。
- **统一内容命令**（`commands/task_cmd.rs`）：`get_task_content(taskId, includeRaw?)` 返回 `todo_core::ContentView`（干净 Markdown、content 元数据、结构化附件数组，默认不含 base64），与 MCP `wm_get_task` 同源；`adopt_remote_content(taskId, expectedRevision?)` 在用户显式确认后采用远端保真正文并清除冲突标记。前端正文渲染必须走 `apps/desktop/src/lib/contentRender.ts`（marked + DOMPurify 清洗 + `zentao-file://` 占位徽标），**禁止任何远端 HTML 未清洗直接进 `v-html`**。
- **MCP 内容契约**：`wm_get_task` 默认返回 `normalized_markdown`（不再是原始 HTML）与 `content` 元数据、`attachments` 元数据；`include_raw=true` 才分页返回 `raw_remote_html`；`wm_get_attachment` 按需读取附件（本地图片返回 MCP image content，默认 2 MiB / 硬上限 5 MiB，超限结构化报错；禅道图片 `read_state=cached/downloadable`，**每次交付前回源校验元数据与任务归属**，未登录/无权限/网络失败返回 `AUTH_REQUIRED`/`FORBIDDEN`/`REMOTE_UNAVAILABLE`，不伪造、不 OCR、不交付旧缓存）；`resources/read` 支持 `wm://tasks/<task_id>/attachments/<id>`。`wm_create_task`/`wm_update_task` 的 `description_format` 只接受 `markdown`/`plain`，拒绝 `html`，`description_markdown` 为兼容别名且不得与 `description` 同时传。

## 代码风格

- **前端**：Vue 3 `<script setup lang="ts">` SFC；Pinia store 用 `xxxStore.ts` 命名放 `src/stores/`；可复用逻辑放 `src/lib/`；样式用 Tailwind CSS 4（通过 `@tailwindcss/vite` 插件，入口 `src/style.css` 含 Vditor 覆盖样式）；图标用 lucide-vue-next。
- **Rust**：标准 rustfmt 默认风格；错误统一用 `thiserror` 定义的 `TodoError`，crate 内用 `crate::error::Result<T>`；序列化字段用 snake_case。
- **文档与提交信息使用中文**（README、git 提交历史均为中文）；代码内注释中英混用。
- `src-tauri/src/lib.rs` 中新增命令后需在 `invoke_handler` 的 `generate_handler!` 列表中注册。
- `db.rs` 中任务行的 SELECT 列清单统一用常量 `TASK_COLUMNS`，新增字段只改该常量并对齐 `map_task` 的索引。

## 测试

- Rust 侧已有测试：`crates/todo-core/src/storage/db.rs` 末尾的 `#[cfg(test)]` 模块（`cargo test -p todo-core` 运行，`Database` 可独立于 Tauri 实例化），覆盖状态机耗时口径、列顺序契约、关键字过滤、null 清空语义，子任务的项目继承/独立计时、状态不联动、聚合排除、级联删除与恢复、禁止二级嵌套，密码条目的 CRUD 往返、搜索范围、分类聚合与字段规范化，以及 v14 内容模型（v12/v13→v14 真实迁移与安全回填、同步冲突不覆盖本地编辑、本地写入声明格式与重算指纹）。`crates/todo-core/src/services/content.rs` 的测试覆盖三种真实禅道图片形态、`onload=`/脚本清理、HTML→Markdown 质量、图片与后文不粘连、外站图片、格式指纹与 Markdown→HTML 发布转换。改动存储层/内容层逻辑时应同步更新/补充这里的测试。
- 集成/同步/发布定向测试：`cargo test -p todo-core --test integration_flow`（临时库 + fake 适配器），覆盖分页去重、失败页不推进水位、重复页终止、状态/时间保留、取消不混为完成、改指派/他人关闭取消/移出执行仍按 ID 更新、时区归一化/历史过滤/非法时间警告、切库在途隔离、重复发布与 unknown 不重发、unknown 人工解除/幂等/操作链/重启持久、本地删除/永久清理不复活、克隆库检测、generation 绑定。禁止使用 dev 默认库或用户数据。
- MCP 协议测试：`cargo test -p wm-mcp`（握手、tools/list、分项权限、只读拒写 isError、空间绑定/generation、正文分段、HTTP token/Host/Origin/Protocol-Version，以及 `wm_get_task` 干净 Markdown/content/attachments、`include_raw` 分页、`wm_get_attachment` 本地图片与站内图片回源校验/缓存/撤权、`description_format` 拒 html、列表不夹带正文/base64），`cargo test -p work-manager-mcp`（真实 HTTP 服务 + 真实 stdio 桥二进制的端到端协议、服务未启动时 APP_UNAVAILABLE、多实例歧义/显式选择/超时可配置）。
- 前端尚未配置测试框架，不要擅自引入；无 CI 配置。
- 验证改动的主要方式：`cargo check --workspace` + `cargo test --workspace`（Rust）+ `pnpm --dir apps/desktop build`（前端类型检查与构建）+ `pnpm tauri dev` 手动验证。页面点击验收由用户判断。

## 安全注意事项

- 数据库文件（`data/*.db*`）包含用户真实数据，已 git 忽略；不要提交、不要读取生产库 `data/tasks.db` 用于调试（开发用 `tasks.dev.db`）。
- `tauri.conf.json` 中 `csp: null`（未启用 CSP）——这是已知现状，改动安全策略需谨慎评估对 Vditor 等依赖的影响。
- 新窗口能力必须在 `src-tauri/capabilities/default.json` 中显式声明权限，否则前端调用会被拒绝（当前已声明 set-always-on-top、set-size、start-dragging、minimize/maximize/close 等窗口权限与 `shell:default`、`dialog:default`）。
- 任务 `attachments` 字段存粘贴图片的 base64 数据，注意数据体积（列表查询应使用不含附件的列清单）。
- **密码条目以明文保存在 SQLite 里**（`password_entries.password`），这是用户明确选择的设计。数据库文件、备份文件、以及任何以当前用户身份运行的进程都能读到明文密码。相关提示已写在设置页与 README；**不要**在日志、错误信息或提交历史里打印密码内容。
- 不要运行具有破坏性的 git 命令（push、reset --hard 等），除非用户明确要求。
