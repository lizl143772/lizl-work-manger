use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;
use todo_core::integrations::zentao::CliZenTaoAdapter;
use todo_core::models::agent::{
    ClaimTaskInput, CompleteTaskInput, HeartbeatInput, LogActivityInput, RequestOwnerInput,
    UpdateProgressInput,
};
use todo_core::models::task::{CreateTaskInput, TaskQuery, TaskStatus};
use todo_core::{
    resolve_app_db_path_strict, DbResolveOptions, ServiceError, WorkManagerService,
};
use wm_mcp::McpHandler;

struct ParsedArgs {
    db: Option<PathBuf>,
    dev: bool,
    init: bool,
    json: bool,
    help: bool,
    subcommand: Option<String>,
    flags: Vec<(String, String)>,
    positionals: Vec<String>,
}

fn parse_args() -> Result<ParsedArgs, String> {
    let mut out = ParsedArgs {
        db: None,
        dev: false,
        init: false,
        json: false,
        help: false,
        subcommand: None,
        flags: Vec::new(),
        positionals: Vec::new(),
    };
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => out.help = true,
            "--json" => out.json = true,
            "--dev" => out.dev = true,
            "--init" => out.init = true,
            "--db" => {
                let val = args.next().ok_or("--db 需要路径参数")?;
                out.db = Some(PathBuf::from(val));
            }
            _ if arg.starts_with("--") => {
                let key = arg.trim_start_matches("--").to_string();
                let val = args
                    .next()
                    .ok_or_else(|| format!("参数 --{key} 缺少值"))?;
                out.flags.push((key, val));
            }
            _ => {
                if out.subcommand.is_none() {
                    out.subcommand = Some(arg);
                } else {
                    out.positionals.push(arg);
                }
            }
        }
    }
    Ok(out)
}

fn flag(parsed: &ParsedArgs, names: &[&str]) -> Option<String> {
    parsed
        .flags
        .iter()
        .rev()
        .find(|(k, _)| names.contains(&k.as_str()))
        .map(|(_, v)| v.clone())
}

fn require_flag_or_pos(
    parsed: &ParsedArgs,
    names: &[&str],
    pos_idx: usize,
    label: &str,
) -> Result<String, String> {
    flag(parsed, names)
        .or_else(|| parsed.positionals.get(pos_idx).cloned())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("缺少 {label}"))
}

fn print_usage() {
    println!(
        "wm - lizl-work-manager CLI 与直连 stdio MCP 服务\n\
         \n\
         用法：\n\
           wm [--db <path>] [--dev] [--init] [--json] <子命令> [参数]\n\
         \n\
         子命令：\n\
           mcp                                    启动直连 SQLite 的 MCP stdio 服务\n\
           list-tasks [--assignee A] [--stage S] [--status ST] [--project P] [--source SRC] [--keyword K] [--limit N]\n\
           get-task <task_id>                     查看任务详情与活动时间线\n\
           create-task --title T [--agent A] [--project P] [--description D] [--priority 0..3] [--assignee A] [--source S] [--stage ST] [--progress 0..100] [--external-ref R]\n\
           claim-task --task-id ID --agent A [--stage S] [--message M]\n\
           update-progress --task-id ID --agent A [--progress 0..100] [--stage S] [--message M]\n\
           log-activity --task-id ID --agent A --message M [--kind K]\n\
           request-owner --task-id ID --agent A --message M\n\
           complete-task --task-id ID --agent A [--message M]\n\
           heartbeat --agent A [--role R] [--status idle|working|blocked] [--task-id ID]\n\
           list-agents                            列出所有已注册 Agent\n\
           list-projects                          列出项目\n\
         \n\
         数据库路径优先级：--db > WM_DB_PATH > db_path.txt > (--dev: data/tasks.dev.db) > %APPDATA%\\com.lizl.workmanager\\data\\tasks.db\n\
         默认拒绝不存在的库路径，初始化新库需显式加 --init。"
    );
}

fn open_service(parsed: &ParsedArgs) -> Result<Arc<WorkManagerService>, String> {
    let resolved = resolve_app_db_path_strict(DbResolveOptions {
        explicit_db: parsed.db.as_deref(),
        dev_mode: parsed.dev,
        init_new: parsed.init,
    })?;
    eprintln!(
        "[wm] 数据库 ({}): {}",
        resolved.source,
        resolved.path.display()
    );
    if parsed.init {
        if let Some(parent) = resolved.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建数据库目录失败：{e}"))?;
        }
    }
    let adapter: Arc<dyn todo_core::ZenTaoAdapter> = Arc::new(CliZenTaoAdapter::new());
    let service = if parsed.init {
        WorkManagerService::open(&resolved.path, adapter)
    } else {
        WorkManagerService::open_existing(&resolved.path, adapter)
    }
    .map_err(|e| format!("打开数据库 {} 失败：{}", resolved.path.display(), e))?;
    Ok(Arc::new(service))
}

fn run_mcp_stdio(service: Arc<WorkManagerService>) -> Result<(), String> {
    let handler = McpHandler::new_direct(service);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("读取 stdin 失败：{e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(resp) = handler.handle_message(trimmed) {
            writeln!(out, "{resp}").map_err(|e| format!("写入 stdout 失败：{e}"))?;
            out.flush().map_err(|e| format!("刷新 stdout 失败：{e}"))?;
        }
    }
    Ok(())
}

fn run_command(parsed: &ParsedArgs, service: &Arc<WorkManagerService>) -> Result<(), ServiceError> {
    let sub = parsed.subcommand.as_deref().unwrap_or("");
    match sub {
        "list-tasks" => {
            let statuses = match flag(parsed, &["status"]) {
                Some(s) => Some(vec![s
                    .parse::<TaskStatus>()
                    .map_err(|_| ServiceError::validation(format!("非法 status：{s}")))?]),
                None => None,
            };
            let limit = flag(parsed, &["limit"])
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(50)
                .clamp(1, 200);
            let page = service.list_tasks(TaskQuery {
                project_id: flag(parsed, &["project", "project-id"]),
                statuses,
                assignee: flag(parsed, &["assignee"]),
                stage: flag(parsed, &["stage"]),
                source: flag(parsed, &["source"]),
                keyword: flag(parsed, &["keyword"]),
                page: Some(1),
                page_size: Some(limit),
                ..Default::default()
            })?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&page).unwrap());
            } else {
                println!("共 {} 条任务：", page.total);
                for t in page.items {
                    println!(
                        "  [{}] {} | status={} | assignee={} | stage={} | progress={}%",
                        t.id,
                        t.title,
                        t.status.to_string(),
                        t.assignee,
                        t.stage.as_deref().unwrap_or("-"),
                        t.progress
                    );
                }
            }
        }
        "get-task" => {
            let task_id = require_flag_or_pos(parsed, &["task-id", "id"], 0, "task_id")
                .map_err(ServiceError::validation)?;
            let task = service.get_task(&task_id, true)?;
            let activities = service.list_task_activities(&task_id, Some(50))?;
            if parsed.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "task": task,
                        "activities": activities
                    }))
                    .unwrap()
                );
            } else {
                println!(
                    "[{}] {}\n  status={} | assignee={} | stage={} | progress={}% | source={}",
                    task.id,
                    task.title,
                    task.status.to_string(),
                    task.assignee,
                    task.stage.as_deref().unwrap_or("-"),
                    task.progress,
                    task.source
                );
                if let Some(desc) = task.description.as_deref() {
                    if !desc.trim().is_empty() {
                        println!("  描述：{desc}");
                    }
                }
                if !activities.is_empty() {
                    println!("  活动时间线（{} 条）：", activities.len());
                    for a in activities {
                        println!(
                            "    - {} [{}] {}: {}",
                            a.created_at,
                            a.kind,
                            a.actor,
                            a.message.as_deref().unwrap_or("")
                        );
                    }
                }
            }
        }
        "create-task" => {
            let title = require_flag_or_pos(parsed, &["title"], 0, "title")
                .map_err(ServiceError::validation)?;
            let agent = flag(parsed, &["agent"]);
            let priority = flag(parsed, &["priority"])
                .map(|v| v.parse::<u8>().map_err(|_| ServiceError::validation("priority 必须为 0-3")))
                .transpose()?;
            let progress = flag(parsed, &["progress"])
                .map(|v| v.parse::<i32>().map_err(|_| ServiceError::validation("progress 必须为 0-100")))
                .transpose()?;
            let source = flag(parsed, &["source"])
                .or_else(|| agent.as_ref().map(|_| "agent".to_string()));
            let assignee = flag(parsed, &["assignee"]).or_else(|| agent.clone());
            let task = service.create_task(
                CreateTaskInput {
                    title,
                    project_id: flag(parsed, &["project", "project-id"]),
                    description: flag(parsed, &["description", "desc"]),
                    priority,
                    parent_id: flag(parsed, &["parent-id"]),
                    assignee,
                    source,
                    progress,
                    stage: flag(parsed, &["stage"]),
                    external_ref: flag(parsed, &["external-ref"]),
                },
                None,
            )?;
            if let Some(ref actor) = agent {
                let _ = service.log_activity(LogActivityInput {
                    task_id: task.id.clone(),
                    agent: actor.clone(),
                    message: format!("创建任务「{}」", task.title),
                    kind: Some("log".into()),
                });
            }
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&task).unwrap());
            } else {
                println!("已创建任务 [{}] {}", task.id, task.title);
            }
        }
        "claim-task" => {
            let task_id = require_flag_or_pos(parsed, &["task-id", "id"], 0, "task_id")
                .map_err(ServiceError::validation)?;
            let agent = require_flag_or_pos(parsed, &["agent"], 1, "agent")
                .map_err(ServiceError::validation)?;
            let task = service.claim_task(ClaimTaskInput {
                task_id,
                agent,
                stage: flag(parsed, &["stage"]),
                message: flag(parsed, &["message", "msg"]),
            })?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&task).unwrap());
            } else {
                println!(
                    "{} 已认领 [{}] {} (stage={})",
                    task.assignee,
                    task.id,
                    task.title,
                    task.stage.as_deref().unwrap_or("-")
                );
            }
        }
        "update-progress" => {
            let task_id = require_flag_or_pos(parsed, &["task-id", "id"], 0, "task_id")
                .map_err(ServiceError::validation)?;
            let agent = require_flag_or_pos(parsed, &["agent"], 1, "agent")
                .map_err(ServiceError::validation)?;
            let progress = flag(parsed, &["progress"])
                .map(|v| v.parse::<i32>().map_err(|_| ServiceError::validation("progress 必须为 0-100")))
                .transpose()?;
            let task = service.update_progress(UpdateProgressInput {
                task_id,
                agent,
                progress,
                stage: flag(parsed, &["stage"]),
                message: flag(parsed, &["message", "msg"]),
            })?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&task).unwrap());
            } else {
                println!(
                    "已更新 [{}] {} -> {}% (stage={})",
                    task.id,
                    task.title,
                    task.progress,
                    task.stage.as_deref().unwrap_or("-")
                );
            }
        }
        "log-activity" => {
            let task_id = require_flag_or_pos(parsed, &["task-id", "id"], 0, "task_id")
                .map_err(ServiceError::validation)?;
            let agent = require_flag_or_pos(parsed, &["agent"], 1, "agent")
                .map_err(ServiceError::validation)?;
            let message = require_flag_or_pos(parsed, &["message", "msg"], 2, "message")
                .map_err(ServiceError::validation)?;
            let activity = service.log_activity(LogActivityInput {
                task_id,
                agent,
                message,
                kind: flag(parsed, &["kind"]),
            })?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&activity).unwrap());
            } else {
                println!("已记录活动 [{}]: {}", activity.actor, activity.message.unwrap_or_default());
            }
        }
        "request-owner" => {
            let task_id = require_flag_or_pos(parsed, &["task-id", "id"], 0, "task_id")
                .map_err(ServiceError::validation)?;
            let agent = require_flag_or_pos(parsed, &["agent"], 1, "agent")
                .map_err(ServiceError::validation)?;
            let message = require_flag_or_pos(parsed, &["message", "msg"], 2, "message")
                .map_err(ServiceError::validation)?;
            let task = service.request_owner(RequestOwnerInput {
                task_id,
                agent,
                message,
            })?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&task).unwrap());
            } else {
                println!("已转交主人确认 [{}] {}", task.id, task.title);
            }
        }
        "complete-task" => {
            let task_id = require_flag_or_pos(parsed, &["task-id", "id"], 0, "task_id")
                .map_err(ServiceError::validation)?;
            let agent = require_flag_or_pos(parsed, &["agent"], 1, "agent")
                .map_err(ServiceError::validation)?;
            let task = service.complete_task_by_agent(CompleteTaskInput {
                task_id,
                agent,
                message: flag(parsed, &["message", "msg"]),
            })?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&task).unwrap());
            } else {
                println!("已完成 [{}] {}", task.id, task.title);
            }
        }
        "heartbeat" => {
            let agent = require_flag_or_pos(parsed, &["agent"], 0, "agent")
                .map_err(ServiceError::validation)?;
            let info = service.upsert_agent_heartbeat(HeartbeatInput {
                agent,
                role: flag(parsed, &["role"]),
                status: flag(parsed, &["status"]),
                current_task_id: flag(parsed, &["task-id", "current-task-id"]),
            })?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&info).unwrap());
            } else {
                println!("心跳已更新: {} ({})", info.name, info.status);
            }
        }
        "list-agents" => {
            let agents = service.list_agents()?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&agents).unwrap());
            } else {
                println!("共 {} 个 Agent：", agents.len());
                for a in agents {
                    println!(
                        "  {} [{}] role={} | task={} | last_heartbeat={}",
                        a.name,
                        a.status,
                        a.role,
                        a.current_task_title.as_deref().unwrap_or("-"),
                        a.last_heartbeat_at.as_deref().unwrap_or("-")
                    );
                }
            }
        }
        "list-projects" => {
            let projects = service.list_projects(false)?;
            if parsed.json {
                println!("{}", serde_json::to_string_pretty(&projects).unwrap());
            } else {
                for p in projects {
                    println!("  [{}] {}", p.id, p.name);
                }
            }
        }
        other => {
            return Err(ServiceError::validation(format!("未知子命令：{other}")));
        }
    }
    Ok(())
}

fn main() {
    let parsed = match parse_args() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("参数错误：{e}");
            std::process::exit(2);
        }
    };

    if parsed.help || parsed.subcommand.is_none() {
        print_usage();
        return;
    }

    let service = match open_service(&parsed) {
        Ok(s) => s,
        Err(e) => {
            if parsed.json {
                eprintln!("{}", json!({"error": e}));
            } else {
                eprintln!("{e}");
            }
            std::process::exit(1);
        }
    };

    if parsed.subcommand.as_deref() == Some("mcp") {
        if let Err(e) = run_mcp_stdio(service) {
            eprintln!("[wm mcp] {e}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(err) = run_command(&parsed, &service) {
        if parsed.json {
            eprintln!("{}", serde_json::to_string(&err).unwrap());
        } else {
            eprintln!("[{}] {}", err.code, err.message);
        }
        std::process::exit(1);
    }
}
