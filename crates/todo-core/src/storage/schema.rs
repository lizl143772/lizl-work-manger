use crate::error::Result;
use rusqlite::Connection;

pub fn migrate(conn: &mut Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY NOT NULL
        );",
    )?;

    let version: i32 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?;

    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                color TEXT NOT NULL DEFAULT '#3b82f6',
                icon TEXT NOT NULL DEFAULT 'folder',
                is_default INTEGER NOT NULL DEFAULT 0,
                is_archived INTEGER NOT NULL DEFAULT 0,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                CHECK (is_default IN (0, 1)),
                CHECK (is_archived IN (0, 1))
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_projects_single_default
            ON projects(is_default) WHERE is_default = 1;

            CREATE UNIQUE INDEX IF NOT EXISTS idx_projects_active_name
            ON projects(name COLLATE NOCASE) WHERE is_archived = 0;

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY NOT NULL,
                project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE RESTRICT,
                title TEXT NOT NULL,
                description TEXT,
                status TEXT NOT NULL DEFAULT 'todo',
                priority INTEGER NOT NULL DEFAULT 0,
                due_date TEXT,
                completed_at TEXT,
                deleted_at TEXT,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                CHECK (status IN ('todo', 'in_progress', 'completed')),
                CHECK (priority BETWEEN 0 AND 3),
                CHECK (length(trim(title)) BETWEEN 1 AND 500)
            );

            CREATE INDEX IF NOT EXISTS idx_tasks_project_id ON tasks(project_id);
            CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
            CREATE INDEX IF NOT EXISTS idx_tasks_created_at ON tasks(created_at);
            CREATE INDEX IF NOT EXISTS idx_tasks_active_project_status
            ON tasks(project_id, status, priority, created_at) WHERE deleted_at IS NULL;

            INSERT INTO schema_migrations (version) VALUES (1);
            ",
        )?;
        tx.commit()?;
    }

    if version < 2 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE tasks ADD COLUMN attachments TEXT;
            INSERT INTO schema_migrations (version) VALUES (2);
            ",
        )?;
        tx.commit()?;
    }

    if version < 3 {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE tasks ADD COLUMN time_spent INTEGER;
            INSERT INTO schema_migrations (version) VALUES (3);
            ",
        )?;
        tx.commit()?;
    }

    if version < 4 {
        // 日历视图按完成时间做范围查询与按天聚合，需要独立索引
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_tasks_completed_at
            ON tasks(completed_at) WHERE deleted_at IS NULL;
            INSERT INTO schema_migrations (version) VALUES (4);
            ",
        )?;
        tx.commit()?;
    }

    if version < 5 {
        // 回收站：按删除时间倒序列出，并按保留期批量清理
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            CREATE INDEX IF NOT EXISTS idx_tasks_deleted_at
            ON tasks(deleted_at) WHERE deleted_at IS NOT NULL;
            INSERT INTO schema_migrations (version) VALUES (5);
            ",
        )?;
        tx.commit()?;
    }

    if version < 6 {
        // 实际开始时间：任务首次进入「进行中」时打点，
        // 让「耗时」不再依赖用户手动填写的任务时间
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE tasks ADD COLUMN started_at TEXT;
            INSERT INTO schema_migrations (version) VALUES (6);
            ",
        )?;
        tx.commit()?;
    }

    if version < 7 {
        // 一次性回填历史数据。
        //
        // v6 之前没有 started_at，导致这批任务的耗时永远是空。
        // 这里用「录入时间」当近似起点补上——注意它是「跨度」而非「纯工时」，
        // 隔天完成的任务会得到很大的值，这是用户明确选择的口径。
        //
        // 只处理 time_spent 为空的行：已经有耗时的（例如按任务时间算出来的）
        // 语义是对的，重算反而会变坏。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            UPDATE tasks
            SET started_at = created_at,
                time_spent = CAST(ROUND((julianday(completed_at) - julianday(created_at)) * 1440) AS INTEGER)
            WHERE deleted_at IS NULL
              AND started_at IS NULL
              AND completed_at IS NOT NULL
              AND time_spent IS NULL
              AND created_at IS NOT NULL
              AND julianday(completed_at) >= julianday(created_at);

            UPDATE tasks
            SET started_at = created_at
            WHERE deleted_at IS NULL
              AND started_at IS NULL
              AND status = 'in_progress'
              AND created_at IS NOT NULL;

            INSERT INTO schema_migrations (version) VALUES (7);
            "
        )?;
        tx.commit()?;
    }

    if version < 8 {
        // 密码条目：独立的表，不与 tasks 混在一起，也不进入任务回收站。
        //
        // 密码字段按用户决策以明文保存（与其它本地数据一致），不做加密；
        // 名称/账号/分类/备注/地址同样明文，便于直接做关键字搜索。
        //
        // 分类是自由文本，不建独立的分类表；这里给 category 建索引，
        // 供分类筛选与 GROUP BY 聚合使用。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS password_entries (
                id TEXT PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                username TEXT,
                password TEXT NOT NULL,
                category TEXT,
                note TEXT,
                url TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                CHECK (length(trim(name)) BETWEEN 1 AND 200),
                CHECK (length(password) BETWEEN 1 AND 500)
            );

            CREATE INDEX IF NOT EXISTS idx_password_entries_category
            ON password_entries(category);

            INSERT INTO schema_migrations (version) VALUES (8);
            ",
        )?;
        tx.commit()?;
    }

    if version < 9 {
        // 子任务：复用 tasks 表，用 parent_id 自关联。
        //
        // 放在同一张表而不是另开一张，是为了让子任务直接继承现有的状态机
        // （todo → in_progress → completed）与耗时口径（started_at /
        // completed_at / time_spent），不必把同一套逻辑实现两遍。
        //
        // ON DELETE CASCADE 保证主任务被彻底删除时子任务不会变成孤儿；
        // 软删除不走外键，由 db.rs 显式级联。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE tasks ADD COLUMN parent_id TEXT REFERENCES tasks(id) ON DELETE CASCADE;

            CREATE INDEX IF NOT EXISTS idx_tasks_parent_id ON tasks(parent_id);

            INSERT INTO schema_migrations (version) VALUES (9);
            ",
        )?;
        tx.commit()?;
    }

    if version < 10 {
        // 禅道集成：数据空间身份、站点/同步范围、远端映射与快照、同步作业、
        // 发布预览/outbox、操作审计、本地幂等键。全部是追加迁移，不改 v1–v9。
        //
        // tasks 只增加两个必要的本地字段：
        // - revision：乐观并发版本号（MCP update_task / 发布确认使用）
        // - personal_note：个人备注，与远端正文分开保存
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS data_space_meta (
                key TEXT PRIMARY KEY NOT NULL,
                value TEXT NOT NULL
            );

            ALTER TABLE tasks ADD COLUMN revision INTEGER NOT NULL DEFAULT 1;
            ALTER TABLE tasks ADD COLUMN personal_note TEXT;

            CREATE TABLE IF NOT EXISTS integration_sites (
                id TEXT PRIMARY KEY NOT NULL,
                provider TEXT NOT NULL DEFAULT 'zentao',
                name TEXT NOT NULL,
                base_url TEXT NOT NULL,
                profile_ref TEXT,
                account TEXT,
                display_name TEXT,
                server_version TEXT,
                cli_version TEXT,
                capabilities_json TEXT NOT NULL DEFAULT '[]',
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                CHECK (enabled IN (0, 1))
            );

            CREATE TABLE IF NOT EXISTS integration_scopes (
                id TEXT PRIMARY KEY NOT NULL,
                site_id TEXT NOT NULL REFERENCES integration_sites(id) ON DELETE CASCADE,
                account TEXT NOT NULL DEFAULT '',
                execution_ids_json TEXT NOT NULL DEFAULT '[]',
                assignment_filter TEXT NOT NULL DEFAULT 'assignedTo',
                status_filter TEXT NOT NULL DEFAULT 'all',
                history_days INTEGER NOT NULL DEFAULT 90,
                interval_minutes INTEGER NOT NULL DEFAULT 5,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                CHECK (enabled IN (0, 1))
            );

            CREATE INDEX IF NOT EXISTS idx_integration_scopes_site
            ON integration_scopes(site_id);

            CREATE TABLE IF NOT EXISTS remote_links (
                id TEXT PRIMARY KEY NOT NULL,
                local_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
                site_id TEXT NOT NULL REFERENCES integration_sites(id) ON DELETE CASCADE,
                object_type TEXT NOT NULL DEFAULT 'task',
                remote_id TEXT NOT NULL,
                raw_status TEXT,
                remote_state TEXT,
                availability TEXT NOT NULL DEFAULT 'active',
                web_url TEXT,
                ignored_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(site_id, object_type, remote_id)
            );

            CREATE UNIQUE INDEX IF NOT EXISTS idx_remote_links_local_identity
            ON remote_links(local_task_id, site_id, object_type)
            WHERE local_task_id IS NOT NULL;

            CREATE INDEX IF NOT EXISTS idx_remote_links_local_task
            ON remote_links(local_task_id)
            WHERE local_task_id IS NOT NULL;

            CREATE TABLE IF NOT EXISTS remote_snapshots (
                link_id TEXT PRIMARY KEY NOT NULL REFERENCES remote_links(id) ON DELETE CASCADE,
                account TEXT,
                base_json TEXT NOT NULL,
                remote_version TEXT,
                remote_updated_at TEXT,
                content_hash TEXT,
                last_seen_at TEXT NOT NULL,
                estimate REAL,
                consumed REAL,
                left_hours REAL,
                raw_status TEXT,
                remote_state TEXT
            );

            CREATE TABLE IF NOT EXISTS sync_checkpoints (
                scope_id TEXT PRIMARY KEY NOT NULL REFERENCES integration_scopes(id) ON DELETE CASCADE,
                cursor_json TEXT,
                last_success_at TEXT,
                last_full_scan_at TEXT,
                last_error TEXT,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sync_jobs (
                id TEXT PRIMARY KEY NOT NULL,
                scope_id TEXT,
                site_id TEXT,
                state TEXT NOT NULL,
                mode TEXT NOT NULL DEFAULT 'full',
                started_at TEXT NOT NULL,
                finished_at TEXT,
                pages_total INTEGER,
                pages_done INTEGER NOT NULL DEFAULT 0,
                tasks_seen INTEGER NOT NULL DEFAULT 0,
                tasks_created INTEGER NOT NULL DEFAULT 0,
                tasks_updated INTEGER NOT NULL DEFAULT 0,
                tasks_skipped INTEGER NOT NULL DEFAULT 0,
                complete INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                data_space_id TEXT,
                generation INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX IF NOT EXISTS idx_sync_jobs_scope_started
            ON sync_jobs(scope_id, started_at DESC);

            CREATE TABLE IF NOT EXISTS publish_previews (
                id TEXT PRIMARY KEY NOT NULL,
                task_id TEXT NOT NULL,
                site_id TEXT NOT NULL,
                execution_id INTEGER NOT NULL,
                task_revision INTEGER NOT NULL DEFAULT 0,
                payload_hash TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                missing_fields_json TEXT NOT NULL DEFAULT '[]',
                warnings_json TEXT NOT NULL DEFAULT '[]',
                expires_at TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_publish_previews_task
            ON publish_previews(task_id);

            CREATE TABLE IF NOT EXISTS publish_outbox (
                operation_id TEXT PRIMARY KEY NOT NULL,
                space_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                site_id TEXT NOT NULL,
                scope_id TEXT,
                idempotency_key TEXT NOT NULL,
                payload_hash TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                expected_revision INTEGER,
                state TEXT NOT NULL,
                attempts INTEGER NOT NULL DEFAULT 0,
                remote_id TEXT,
                remote_web_url TEXT,
                last_error TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                UNIQUE(space_id, idempotency_key)
            );

            CREATE INDEX IF NOT EXISTS idx_publish_outbox_task
            ON publish_outbox(task_id);

            CREATE TABLE IF NOT EXISTS operations (
                id TEXT PRIMARY KEY NOT NULL,
                kind TEXT NOT NULL,
                status TEXT NOT NULL,
                task_id TEXT,
                site_id TEXT,
                remote_id TEXT,
                request_json TEXT,
                result_json TEXT,
                error_code TEXT,
                error_message TEXT,
                retryable INTEGER NOT NULL DEFAULT 0,
                next_action TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS idempotency_keys (
                space_id TEXT NOT NULL,
                key TEXT NOT NULL,
                scope TEXT NOT NULL,
                payload_hash TEXT NOT NULL,
                entity_id TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (space_id, key)
            );

            INSERT INTO schema_migrations (version) VALUES (10);
            "
        )?;
        tx.commit()?;
    }

    if version < 11 {
        // r2 审查修复：
        // - 站点明确时区（默认 Asia/Shanghai），用于把禅道日期归一化为 UTC；
        // - unknown 发布操作的“人工确认未创建并解除”审计字段与新旧操作链。
        // 全部为追加迁移，不改 v10。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE integration_sites ADD COLUMN timezone TEXT NOT NULL DEFAULT 'Asia/Shanghai';

            ALTER TABLE operations ADD COLUMN resolved_at TEXT;
            ALTER TABLE operations ADD COLUMN resolved_by TEXT;
            ALTER TABLE operations ADD COLUMN resolution_reason TEXT;
            ALTER TABLE operations ADD COLUMN supersedes_operation_id TEXT;

            ALTER TABLE publish_outbox ADD COLUMN resolved_at TEXT;
            ALTER TABLE publish_outbox ADD COLUMN resolved_by TEXT;
            ALTER TABLE publish_outbox ADD COLUMN resolution_reason TEXT;
            ALTER TABLE publish_outbox ADD COLUMN supersedes_operation_id TEXT;

            ALTER TABLE sync_jobs ADD COLUMN snapshot_updates INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE sync_jobs ADD COLUMN warnings_json TEXT;

            INSERT INTO schema_migrations (version) VALUES (11);
            ",
        )?;
        tx.commit()?;
    }

    if version < 12 {
        // r3 审查修复：
        // - 已映射对象重核的公平轮转与不可访问诊断；
        // - 同步作业记录本轮重核覆盖/待核查数量。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE remote_links ADD COLUMN last_rechecked_at TEXT;
            ALTER TABLE remote_links ADD COLUMN last_error TEXT;

            ALTER TABLE sync_jobs ADD COLUMN recheck_checked INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE sync_jobs ADD COLUMN recheck_pending INTEGER NOT NULL DEFAULT 0;

            INSERT INTO schema_migrations (version) VALUES (12);
            ",
        )?;
        tx.commit()?;
    }

    if version < 13 {
        // item110 来源标识：
        // - remote_links 记录关联建立方式（imported 同步导入 / published 本地发布 /
        //   bound 手动绑定）；历史链接无法证实方向，保持 NULL（展示为 unknown），
        //   不把已关联任务猜成导入。
        // - 仅回填可证实的事实：succeeded 的发布 outbox（站点 + 远端编号 + 本地任务
        //   三者一致）证明该链接由发布建立。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE remote_links ADD COLUMN origin TEXT;

            UPDATE remote_links SET origin = 'published'
            WHERE origin IS NULL AND local_task_id IS NOT NULL
              AND EXISTS (
                SELECT 1 FROM publish_outbox po
                WHERE po.state = 'succeeded'
                  AND po.site_id = remote_links.site_id
                  AND po.remote_id = remote_links.remote_id
                  AND po.task_id = remote_links.local_task_id
              );

            INSERT INTO schema_migrations (version) VALUES (13);
            ",
        )?;
        tx.commit()?;
    }

    if version < 14 {
        // item112 统一内容模型：
        // - content_format 显式声明 description 的真实格式（html/markdown/plain/unknown）；
        // - raw_remote_html 保留远端保真 HTML（与 remote_snapshots 的“最近一次远端 JSON”区分）；
        // - content_hash 是 (content_format, description) 的 SHA-256 指纹；
        // - last_synced_desc_hash 记录上次从远端落地时的正文指纹，用于判断本地是否编辑过；
        // - remote_desc_conflict 标记“远端正文变化但本地也编辑过”，同步绝不静默覆盖。
        //
        // 存量 content_format 的安全回填不在这里用 SQL 一刀切：需要读
        // remote_snapshots.base_json 里的 desc 与当前正文逐字比较，改由
        // Database::backfill_content_metadata（Rust）在迁移后执行，可安全重复运行。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE tasks ADD COLUMN content_format TEXT;
            ALTER TABLE tasks ADD COLUMN raw_remote_html TEXT;
            ALTER TABLE tasks ADD COLUMN content_hash TEXT;
            ALTER TABLE tasks ADD COLUMN last_synced_desc_hash TEXT;
            ALTER TABLE tasks ADD COLUMN remote_desc_conflict INTEGER NOT NULL DEFAULT 0;

            INSERT INTO schema_migrations (version) VALUES (14);
            ",
        )?;
        tx.commit()?;
    }

    if version < 15 {
        // item114 受控远端图片读取：
        // - 只保存缓存元数据与内容指纹；缓存文件在应用缓存目录按数据空间隔离存放；
        // - `site_origin` 记录抓取时的 scheme://host:port，站点改址后旧缓存自动失效；
        // - `cache_key` 是应用生成的不透明文件名，绝不使用远端路径；
        // - 站点删除时由外键级联清理元数据（缓存文件由服务层同步删除）。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS remote_file_cache (
                site_id TEXT NOT NULL REFERENCES integration_sites(id) ON DELETE CASCADE,
                file_id TEXT NOT NULL,
                local_task_id TEXT,
                object_type TEXT,
                object_id TEXT,
                mime TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                sha256 TEXT NOT NULL,
                cache_key TEXT NOT NULL,
                source TEXT NOT NULL DEFAULT 'zentao',
                read_state TEXT NOT NULL DEFAULT 'cached',
                site_origin TEXT NOT NULL,
                fetched_at TEXT NOT NULL,
                expires_at TEXT,
                last_verified_at TEXT,
                PRIMARY KEY (site_id, file_id)
            );

            CREATE INDEX IF NOT EXISTS idx_remote_file_cache_task
            ON remote_file_cache(local_task_id);
            CREATE INDEX IF NOT EXISTS idx_remote_file_cache_fetched
            ON remote_file_cache(fetched_at);

            INSERT INTO schema_migrations (version) VALUES (15);
            ",
        )?;
        tx.commit()?;
    }

    if version < 16 {
        // item114 r2 F3：缓存绑定实际使用的登录主体。
        // - `principal_key` 是 SDK profile 的 `account@normalizedServer`（不含 token）；
        // - `principal_account` 仅用于排障/展示；
        // - 旧 v15 记录为 NULL，读取时按 stale 处理并回源重新绑定，绝不无校验复用。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE remote_file_cache ADD COLUMN principal_key TEXT;
            ALTER TABLE remote_file_cache ADD COLUMN principal_account TEXT;

            INSERT INTO schema_migrations (version) VALUES (16);
            ",
        )?;
        tx.commit()?;
    }

    if version < 17 {
        // AI Bot 可操作 + 实时看板：
        // - tasks 增加 assignee / source / progress / stage / external_ref；
        // - 新增 agents 表记录 Bot 状态与心跳；
        // - 新增 task_activity 表记录任务操作时间线。
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            ALTER TABLE tasks ADD COLUMN assignee TEXT NOT NULL DEFAULT 'me';
            ALTER TABLE tasks ADD COLUMN source TEXT NOT NULL DEFAULT 'me';
            ALTER TABLE tasks ADD COLUMN progress INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE tasks ADD COLUMN stage TEXT;
            ALTER TABLE tasks ADD COLUMN external_ref TEXT;

            CREATE INDEX IF NOT EXISTS idx_tasks_assignee ON tasks(assignee);
            CREATE INDEX IF NOT EXISTS idx_tasks_stage ON tasks(stage);

            CREATE TABLE IF NOT EXISTS agents (
                name TEXT PRIMARY KEY,
                role TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'idle',
                current_task_id TEXT REFERENCES tasks(id) ON DELETE SET NULL,
                last_heartbeat_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS task_activity (
                id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
                actor TEXT NOT NULL,
                kind TEXT NOT NULL,
                message TEXT,
                progress INTEGER,
                created_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_task_activity_task_created
            ON task_activity(task_id, created_at);

            INSERT INTO schema_migrations (version) VALUES (17);
            ",
        )?;
        tx.commit()?;
    }

    Ok(())
}
