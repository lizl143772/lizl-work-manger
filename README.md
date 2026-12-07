# lizl 待办管理

一款基于 **Tauri 2 + Vue 3 + Rust + SQLite** 的桌面待办事项管理应用，支持项目管理、任务优先级、富文本笔记、桌面小窗等功能。

![应用截图](docs/screenshot.png)

## 功能特性

### 任务管理
- **待办列表**：聚合显示所有项目的未完成任务，卡片上标注所属项目
- **状态页签**：顶部「全部 / 未开始 / 进行中」页签快速切换，各带任务计数
- **优先级**：折叠态点击旗帜即可循环切换（无/低/中/高），卡片边框颜色随优先级变化（高=红、中=橙、低=蓝）
- **右键菜单**：二级菜单设计，一级保留标记优先级/设置项目/删除任务入口
- **任务详情**：点击卡片展开，内置 Vditor 所见即所得 Markdown 编辑器（支持 Typora 风格快捷键）
- **图片附件**：卡片内 Ctrl+V 直接粘贴图片，点击可放大预览
- **时间规划**：设置任务时间、实际开始时间与完成时间，自动计算耗时（开始时间优先，缺省退回任务时间）
- **删除撤销**：删除后 5 秒内可一键撤销

### 任务详情抽屉
- **右侧抽屉**：点击任意任务卡片，右侧滑出详情面板（540px 宽，带遮罩，Esc 或点遮罩关闭）
- **标题可改**：抽屉顶部标题直接输入即改，失焦自动保存
- **状态切换**：未开始 / 进行中 / 已完成三档分段按钮，切换即自动打点开始与完成时间
- **描述编辑（阅读/编辑双模式）**：同步任务默认进入「阅读」态，正文经安全清洗后排版显示；点「编辑」才进入 Vditor，且只编辑 Markdown 基准（HTML 源会先归一为 Markdown，不会把原始 HTML 灌进编辑器），支持 Ctrl+V 粘贴图片
- **禅道图片按需读取**：正文里的站内图片显示为「📷 附件 #ID（禅道站内图片，可在下方按需读取）」徽标与结构化卡片；卡片可调用应用受控通道读取真实图片（需本机 `zentao-cli` 已登录该站点），未登录时明确提示 `AUTH_REQUIRED` 与下一步，不裂图、不泄漏裸 HTML，也不让页面直接请求远端 URL
- **远端正文冲突**：远端正文更新但本地也编辑过时，保留本地内容并提示，可折叠查看远端原文或显式「采用远端正文」
- **时间规划**：一屏看清任务时间、实际开始、完成与耗时，可随时手动修正
- **移动项目**：底部下拉直接换项目，跟随主任务的子任务一起走

### 子任务
- **快捷添加**：抽屉内直接输入子任务标题，回车即加，焦点保留可连续录入多条
- **独立计时**：子任务有自己的开始时间、完成时间与耗时，点状态圆圈即自动打点（未开始 → 进行中 → 已完成）
- **进度可视**：卡片上显示 `已完成数/总数` 徽标，抽屉内带进度条；全部完成时进度条转绿
- **手动改状态**：子任务全部完成**不会**自动完成主任务，只作提示，主任务状态需手动修改
- **行内编辑**：子任务标题点击即可重命名，悬停可调时间规划或删除（子任务删除为永久删除）

### 多视图
- **日历视图**：按天聚合任务的创建/完成活跃度，点日期可查看当天明细
- **回收站**：软删除任务的集中管理，支持恢复、批量/单条彻底删除，可按保留天数自动清理
- **统计视图**：近 30 天完成/创建趋势、耗时统计、未完成按项目与优先级分布
- **设置视图**：时间范围、侧栏 Tab、日历口径、置顶、小窗尺寸、回收站保留天数等偏好设置

### 密码管理
- **独立视图**：侧栏「菜单」里的「密码」入口，与日历/回收站/统计同级
- **六个字段**：名称、账号、密码、分类、备注、地址；名称与密码必填
- **搜索**：关键字模糊匹配名称 / 账号 / 分类 / 备注 / 地址（**不搜密码本身**）
- **分类筛选**：分类是自由文本，筛选器自动列出已用分类及各自的条数
- **显示 / 隐藏**：密码默认打码，逐条点眼睛切换明文（状态不落盘，刷新后回到打码）
- **一键复制**：点复制图标把密码写入系统剪贴板
- ⚠️ **密码以明文保存在本地 SQLite 数据库里**，没有加密。数据库文件、备份文件以及任何以当前用户身份运行的程序都能读到明文密码，请注意设备与备份文件的安全

### 项目管理
- 新建/编辑项目时可选择 **8 种图标** 和 **7 种预设颜色**（默认蓝色）
- 侧栏项目右键菜单：编辑、删除（删除后任务自动移回收件箱）
- 侧栏实时显示各项目未完成任务数

### 窗口框架
- **无边框窗口 + 自定义标题栏**：空白处拖动窗口，双击切换最大化
- **钉在桌面**：一键置顶，状态持久化，重启后自动恢复
- **桌面小窗模式**：默认 380×560（尺寸可在设置页自定义）紧凑小窗自动置顶，「进行中 / 未开始」快速切换，显示项目、时间与优先级色条，点圆圈即可开始/暂停任务
- 保留最小化 / 最大化 / 关闭按钮

## 正文格式、安全渲染与禅道图片

- **统一内容模型**：任务的 `description` 是唯一编辑基准，数据库额外记录 `content_format`（`html` / `markdown` / `plain` / `unknown`）、远端保真 `raw_remote_html`、正文指纹 `content_hash` / `last_synced_desc_hash` 与冲突标记 `remote_desc_conflict`。干净 Markdown 由后端按需派生，**不回写正文**，页面与 AI（MCP）读的是同一份口径。
- **安全渲染**：前端正文统一经 `marked` 渲染后再用 **DOMPurify** 清洗；任何远端 HTML 都不会未清洗直接进入 `v-html`。`<script>`、`onload=`、`onerror=`、`javascript:` 等都会被清除。
- **禅道图片**：后端用真正的 HTML 解析器（html5ever）识别三种真实形态（`{91.png}` + alt 路由、外包 `<a>`、已展开的 `src`），统一改写为 `![附件 #N](zentao-file://<site_id>/N.ext)`，前端渲染为占位徽标/卡片；解析不出文件 ID 时保留明确占位，绝不静默删图。
- **受控图片读取与缓存（schema v16）**：站内图片经官方禅道 API v2 `GET /api.php/v2/files/<id>/download` 按需读取（**不是** Web 端 `index.php?m=file...` 路由，后者即使带 API Token 也会 302 到登录页）。凭据只由官方 `zentao-api` SDK 的 profile provider 在子进程中读取本机 `zentao-cli` 已保存的登录态，token 不进入应用日志/正文/MCP 配置；profile 选择按官方 `normalizeSiteUrl` 校验 scheme/host/port/basePath 完整身份，歧义直接拒绝、不回退到其他账号。应用只接受“某任务里真实存在的附件”（`task_id + attachment_id`），不接受任意 URL 或裸 fileID；下载不跟随重定向、拒绝跨站、按文件魔数校验 PNG/JPEG/GIF/WebP/BMP，HTML/SVG/文本一律拒绝，默认 2 MiB、硬上限 5 MiB。**每次交付（包括缓存命中）都先用当前登录主体回源校验文件元数据，并校验 objectType/objectID 与当前远端任务一致**；401/403/404 立即失效相关缓存，网络失败不交付旧字节。缓存绑定实际 profile 主体（`account@normalizedServer`，不含 token），按数据空间与站点隔离、文件名不透明、原子写入并记录 SHA-256，默认 7 天有效、总容量 64 MiB；有效期只表示缓存新鲜度，不代表跳过权限校验。站点停用/改址/删除/换账号与切库会拒绝在途旧身份结果。
- **同步不丢稿**：远端正文变化且本地已编辑时，只更新远端原文并标记冲突，绝不静默覆盖本地正文；可在详情里查看远端原文或显式「采用远端正文」。
- **发布方向**：本地 Markdown/纯文本正文在发布预览阶段统一转为基础安全 HTML，预览看到的内容就是实际发给禅道 `--desc` 的内容。

## 技术栈

| 层 | 技术 |
|---|---|
| 前端 | Vue 3 + TypeScript + Vite + Pinia + Tailwind CSS 4 + Vditor + marked + DOMPurify |
| 桌面端 | Tauri 2 |
| 后端 | Rust（独立 crate `todo-core`，含同步/发布领域服务） |
| 应用 MCP | Rust crate `wm-mcp`（JSON-RPC / Streamable HTTP）+ `work-manager-mcp`（stdio 桥） |
| 数据库 | SQLite（rusqlite，WAL 模式） |

## 项目结构

```
├── apps/desktop/        # Vue 3 前端
│   └── src/
│       ├── components/  # 侧栏、任务卡片、列表、小窗、同步中心、发布对话框等
│       ├── stores/      # Pinia 状态（任务、项目、UI、设置、集成）
│       └── lib/         # Tauri API 封装、窗口控制、耗时格式化
├── crates/todo-core/    # Rust 核心：模型、SQLite 存储、同步/发布领域服务、禅道 CLI 适配器
├── crates/wm-mcp/       # 应用 MCP：协议、工具、loopback HTTP
├── crates/work-manager-mcp/ # MCP stdio 桥（不打开数据库）
├── src-tauri/           # Tauri 壳（命令、窗口配置、权限）
└── data/                # SQLite 数据文件
```

## 本地开发

```bash
# 安装依赖
pnpm install

# 启动开发模式（前端 Vite + Tauri 窗口）
pnpm tauri dev

# 仅前端构建
pnpm --dir apps/desktop build

# Rust 检查与定向测试
cargo check --workspace
cargo test -p todo-core --test integration_flow
cargo test -p wm-mcp
cargo test -p work-manager-mcp
```

> 注意：修改 `tauri.conf.json` 或 `capabilities/` 权限文件后，需要完全重启 `pnpm tauri dev` 才会生效。

## 禅道同步与任务发布

### 1. 安装并登录官方 CLI

本应用通过本机已安装的官方 [zentao-cli](https://github.com/easysoft/zentao-cli) 访问禅道，不在应用内保存密码。

```bash
npm install -g zentao-cli
zentao --version          # 本机验证为 0.4.4
zentao auth login --server <站点地址>  # 默认不切换当前账号；确需切换时再加 --select
zentao profile            # 可查看/切换已保存账号
```

应用会自动定位 npm 全局安装的 `node` + `zentao-cli/bin/zentao.js`（Windows 下不会用 cmd.exe 解释任务标题）。若安装位置特殊，可设置环境变量 `WM_ZENTAO_BIN` 指向 `zentao.js`、`zentao.exe` 或 `zentao.cmd`。

### 2. 配置集成范围

设置页「禅道集成」填写：

- 站点名称与地址（展示/打开任务用）
- CLI profile 引用（对应 `zentao --profile`，留空用默认账号）
- 账号名（仅展示）
- 同步执行范围：点「加载执行」多选，或手动填写执行 ID
- 站点时区（默认 `Asia/Shanghai`，也可填 `+08:00`）；用于把禅道日期归一化为 UTC
- 历史完成窗口（默认 90 天；未完成任务不设创建时间下限）
- 轮询间隔（默认 5 分钟）

点「测试 CLI」只探测本机 CLI 版本与离线 help 能力；点「测试站点」会额外做一次只读执行列表请求，验证该站点的账号/连通性。服务器版本未由 CLI 暴露时不会冒充已探测。站点版本、权限或自定义工作流不支持时，同步/发布会明确报错，不会静默绕过。

### 3. 同步规则（重要）

- 抓取口径：按所选执行调用 `task list --browse-type all` 分页扫描**全部状态**，不再只依赖 `my tasks --browse-type assignedTo`。这样他人完成、关闭、取消或改指派后，任务不会从同步视野里消失。
- 新导入仍限定“本人相关”：只有 `assignedTo`、`openedBy`、`finishedBy`、`closedBy`、`canceledBy` 中至少一个等于配置账号时才导入；不会把整个执行里所有人的任务无提示导入。已映射任务不受此过滤，始终继续观察。
- 每轮结束会对已映射远端 ID 做 GET 重核（默认预算 500 条）：按 `last_rechecked_at` 最久未观察优先公平轮转；本轮页面已观察的对象不重复 GET，超出预算的会显示“待核查数量”并留到后续轮次，长期运行不会永久饥饿。
- 重核遇到权限/不可访问/404 时会把链接标记为 `inaccessible`、同步标记 `partial` 并保留本地任务；**不会删除本地任务或判定远端删除**。恢复可访问后自动回到 active。
- 即使任务被移出所选执行、改指派或进入 closed/cancel，也会继续更新快照。
- 启动后 5 秒补拉一次；失败指数退避（实际上限 30 分钟，±20% 抖动），同一时间只有一个同步作业。分页失败会明确标记 partial，且不推进“最后成功”水位。
- 每轮完整分页，按 `(站点, 任务, 远端编号)` 去重；重复页会安全终止。
- 时间归一化：`Y-m-d`、`Y-m-d H:i:s`、带偏移 RFC3339 都按站点时区转成 UTC 存库；原始字符串保留在远端快照。解析失败会写明确警告并保留导入，不会静默取消历史过滤，也不会用同步时刻补齐。
- 暂停投影为「进行中 + 暂停标记」；取消/关闭-取消/未知终结**不会**算作完成，也不会污染本地完成统计。
- 远端列表里消失不代表删除；本地删除只影响本地，**不会删除禅道任务**；已软删除/永久清理的任务不会被下一轮同步复活。
- 统一完成口径：统计、日历、任务计数与「已完成」列表都会排除已映射且远端状态为 `cancelled` / `closed_cancel` / `unknown` 的任务；纯本地完成与远端 `done` 正常计入。取消任务的本地记录与原始完成时间仍保留在详情中，便于审计，但不再进入默认聚合。
- 个人备注与远端正文分开保存，同步不会覆盖个人备注。
- **来源标识**：任务卡片与详情抽屉显示中文来源标签——同步导入显示「禅道同步」、本地发布显示「禅道关联·本地发布」、手动绑定显示「禅道关联·手动绑定」；v13 之前的历史关联无法证实方向，统一显示「禅道关联」，不编造导入事实。来源取自 `remote_links` 的真实关联值（provider + origin），不从标题或正文推断；与同步可用性分开表达，远端不可访问（`inaccessible`）时来源标签依然显示。仅由 `succeeded` 发布记录证明的历史链接在迁移时回填为「本地发布」。

### 4. 发布本地任务到禅道

1. 在应用里创建本地草稿（离线可用）。
2. 打开任务详情抽屉，点「发布到禅道」。
3. 选择站点/执行，应用加载动态上下文（类型、成员、需求、模块与必填字段）。
4. 补齐负责人、类型、需求、优先级、工时等，点「生成预览」。
5. 确认预览后发布。应用会先写持久 outbox，再调用 CLI 创建，最后用 `task get` 核验并回填禅道编号和链接。

结果不确定（超时、进程中断、创建成功但 GET 核验失败）时状态是 **unknown**：

- 先到禅道核查是否已经创建；
- **若确认远端未创建**：在同步中心点「确认未创建并解除」，或调用应用 MCP `wm_resolve_unknown_operation`。必须填写核查原因并勾选确认；操作会变为 `resolved`（保留原 operation、时间、操作者、原因与新旧操作链），不会自动把“查不到”当成不存在；
- 若远端已创建：在任务详情「绑定已有」填入远端编号，应用会 GET 核验后再绑定，并把原操作接回；
- 解除后重新预览发布即可；不能通过换 `idempotency_key` 绕过尚未解除的 unknown；
- **不要直接重复发布**。同 `idempotency_key` 会返回原 operation，不会再次创建；同 key 不同内容会报 `IDEMPOTENCY_CONFLICT`。
- 应用不承诺服务端严格 exactly-once（CLI 未证明支持 Idempotency-Key）。

### 5. 应用 MCP（AI 接入）

应用自带一个本机 MCP，供 Orca 等 AI 客户端读写本地任务、查询同步状态并发起发布；它**不是**禅道原生 MCP 的替代，禅道原生 MCP 可用于补充只读查询。

- 入口：Tauri 进程内的 loopback Streamable HTTP（默认 `http://127.0.0.1:47831/mcp`，端口被占用会自动回落）。
- stdio 桥：`work-manager-mcp` 读取 `mcp-instances/<instance>.json` / `mcp.json` 索引并转发到 loopback；桥本身**不打开 SQLite**。
- 鉴权：即使 localhost 也要求 Bearer token，并校验 Host/Origin；token 稳定保存在 `%APPDATA%\com.lizl.workmanager\mcp-token.txt`，不在界面或日志显示明文。无效 `MCP-Protocol-Version` 返回 HTTP 400。
- **写权限按用途分开、默认全关**：本地任务写、同步执行、禅道发布/绑定、解除未知操作四项独立开关；旧版 `allow_write` 只迁移为「本地任务写」，不会隐式打开远端写。拒绝时返回工具 `isError` + 结构化 `FORBIDDEN`，服务端每次调用都校验。
- **写工具必须携带空间绑定**：`data_space_id` + `expected_generation`（先调用 `wm_app_info` 获取）。缺省直接拒绝；切库后（包括切回同一 space_id 的新 generation）旧请求被拒绝，不能静默写当前库。读请求可省略绑定，但返回当前身份。
- 工具：`wm_app_info`、`wm_list_projects`、`wm_list_tasks`、`wm_get_task`、`wm_get_attachment`、`wm_list_subtasks`、`wm_get_zentao_context`、`wm_prepare_publish`、`wm_publish_task`、`wm_bind_remote_task`、`wm_sync_now`、`wm_resolve_unknown_operation`、`wm_get_operation`、`wm_create_task`、`wm_update_task`。
- **结构化来源**：`wm_list_tasks` / `wm_get_task` 每条任务带 `remote` 对象（`provider` / `origin` / `remote_id` / `web_url` / `availability` / `last_synced_at` 等），`origin` 取值 `imported`（同步导入）/ `published`（本地发布）/ `bound`（手动绑定）/ `unknown`（历史关联不可证），与界面标签一致；AI 判断来源应读这些字段，不要从标题或正文猜测。`wm_get_task` 的文本摘要也会写明来源。列表默认不含正文与附件，来源字段不受影响，权限约束不变。
- **正文格式契约**：`wm_get_task` 默认返回后端派生的干净 Markdown（`normalized_markdown`），不再是远端原始 HTML；同时返回 `content` 元数据（`source_format` / `derived_from_html` / `raw_available` / `local_edited` / `remote_desc_conflict`）。正文最多返回 8000 字符，可用 `max_description_chars` / `description_offset` 分段读取，带 `description_has_more` 与 `next_description_offset`；`include_raw=true` 时另按同样上限分页返回 `raw_remote_html`（远端保真原文）。
- **附件按需读取**：`wm_get_task` 的 `attachments` 只给元数据（`id` / `uri` / `source` / `site_id` / `file_id` / `mime` / `read_state` / `can_fetch` / `cache_state` / `remote_url`），**绝不内联 base64**。用 `wm_get_attachment(task_id, attachment_id, max_bytes?)` 按需取：本地粘贴图片（`source=local`）与禅道站内图片（`source=zentao`，`read_state=cached/downloadable`）在字节上限内返回 MCP `image` content（默认 2 MiB、硬上限 5 MiB，超限返回 `TOO_LARGE`）；站内图片经受控 API v2 通道读取，**每次交付前都回源校验元数据与任务归属**，未登录/无权限/远端不可用分别返回 `AUTH_REQUIRED` / `FORBIDDEN` / `REMOTE_UNAVAILABLE` 与下一步，缓存命中也不能跳过校验；AI 无需知道下载地址、cookie、token 或缓存路径；HTML/SVG/文本不会作为位图返回，不读凭据、不做 OCR；外站图片只给链接。也可用 `resources/read` 读取 `wm://tasks/<task_id>/attachments/<attachment_id>`。
- **写正文格式**：`wm_create_task` / `wm_update_task` 的 `description_format` 只接受 `markdown`（默认）或 `plain`，**拒绝 `html`**；兼容别名 `description_markdown`，与 `description` 同时传会报冲突错误。`wm_update_task` 只修改本地，不触碰远端禅道。
- 不暴露密码、任意 SQL、shell、任意路径工具；写操作全部走与页面相同的 Rust 领域服务。
- 应用未启动时桥返回清晰的 `APP_UNAVAILABLE`；不会隐式启动应用窗口。stdio 读超时可配置（默认 300 秒，`WM_MCP_TIMEOUT_SECS` 或设置页），超时会提示“服务端可能仍在运行，请用 wm_get_operation / 同步中心查询，不要重复发布”。

Orca / 其他 MCP 客户端（stdio）示例：

```json
{
  "mcpServers": {
    "lizl-work-manager": {
      "command": "work-manager-mcp",
      "args": []
    }
  }
}
```

若 `work-manager-mcp` 不在 PATH，请填它的绝对路径（开发构建在 `target/debug/work-manager-mcp.exe`）。也可以直接连接 HTTP：`http://127.0.0.1:47831/mcp`，请求头 `Authorization: Bearer <mcp-token.txt 中的 token>`。

**多实例**：开发版和发布版同时打开时，每个实例写自己的 `mcp-instances/<id>.json` 并每 30 秒心跳。桥默认读取索引；若有多个存活实例，会返回清晰错误而**不会选最后写入者**。此时请用 `WM_MCP_INSTANCE=<instance_id>`（或 `work-manager-mcp --instance <id>`）或 `WM_MCP_CONFIG=<实例文件>` 明确选择；设置页会列出实例 ID 并生成带 `env` 的配置示例。

### 6. 失败恢复与已知限制

- 同步失败：先看「禅道同步」同步中心的最后错误、分页进度与警告；修复网络/权限后手动同步或等下一轮。失败页/重核网络失败不会推进水位，恢复后会重新扫描。
- 发布 unknown：先核查；确认未创建则「确认未创建并解除」，已创建则「绑定已有」。不要盲目补发。
- 切换数据库：进行中的旧请求会被拒绝（`DATA_SPACE_CHANGED`），不会写入新库；开发库（`data/tasks.dev.db`）与发布库分开。
- **克隆库**：应用在应用配置目录维护 `space-registry.json`。启动与切库都会在打开读写连接/迁移/WAL/恢复作业**之前**用只读 immutable 方式检查身份；克隆或无法确认时默认拒绝，目标文件、schema 与 `-wal/-shm` 都不会被改动。启动失败会回落到默认库或 `data/recovery.db` 并在设置页提示，不会为了打开 UI 改写备份。
- **显式生成新身份**：只有用户明确确认后，才在同一事务里把 `data_space_meta`、`publish_outbox.space_id`、`idempotency_keys.space_id`、`sync_jobs.data_space_id` 迁移到新身份；unknown 操作继续阻塞同任务重发，旧 operation/审计仍可追溯。存在 `sending` 发布或 `running` 同步作业时拒绝身份重置，需等作业停稳。
- 已知限制：本轮不包含双向状态流转、附件上传、复杂子任务树、跨机 OAuth、独立常驻后台。关闭应用或电脑休眠时没有实时同步；Orca 也没有禅道事件，不能承诺“禅道一变更就触发”。
- 图片读取：需要本机 `zentao-cli` 已登录对应站点（建议 `zentao auth login --server <站点地址>`；默认不切换当前账号，确需切换再加 `--select`）；凭据由官方 SDK profile provider 在子进程中读取，应用不保存密码/token。每次交付前都回源校验，登录态失效/撤权时返回 `AUTH_REQUIRED`/`FORBIDDEN` 且不交付旧缓存，网络失败不交付旧图，也不会把登录页当图片。不做 OCR，也不做附件上传。
- 运维：`operations` 审计暂未自动清理，后续可按保留期清理；多实例共享同一份首选项/令牌，但每个实例的 loopback 端口与实例文件独立。
- 重核预算超出时不会假称完整：同步结果会给出本轮重核数/待核查数并在 warnings 说明；重核失败会 partial。长期未观察对象按最久优先轮转，重启后仍继续。
- 真实站点验证：本机 CLI 契约已按 0.4.4 离线 help 核实；实际服务器版本、权限、自定义字段与 idempotency 能力仍需要目标站点只读探测后再确认。

## 数据存储

任务与项目数据保存在本地 SQLite 数据库，无任何云端依赖，离线可用。

**数据库位置可以自己选**：设置页「数据 → 更换数据库文件」里可以浏览选择任意 `.db` 文件，或直接填写绝对路径；切换后立即生效并被记住，下次启动直接用它（设置页的「恢复默认位置」可以退回默认位置）。切换只改「用哪个文件」，不会删除或改动原来的数据库文件。

- 默认位置：应用数据目录下的 `data/tasks.db`（即 `%APPDATA%\com.lizl.workmanager\data\tasks.db`）
- 开发模式下默认用仓库里的 `data/tasks.dev.db`
- 数据库结构由版本化迁移维护（当前 schema v14）。v14 为任务正文追加内容模型字段；存量数据升级时会按「无远端关联=markdown / 与远端快照完全一致=html / 其余=unknown」安全回填，不会把用户已编辑的 Markdown 误判成 HTML。
