//! 官方禅道 CLI 适配器（本机 0.4.4 契约）。
//!
//! - 只调用固定子命令与白名单参数，使用 `std::process::Command` 的 argv 形式，
//!   不经过 shell 字符串拼接；
//! - Windows 上 npm 全局安装的是 `zentao.cmd`，这里优先解析到
//!   `node.exe <...>/node_modules/zentao-cli/bin/zentao.js`，避免用 cmd.exe 解释
//!   任务标题等用户输入；
//! - 不读取、记录或输出任何凭据；账号只通过 CLI 的 `--profile` 引用。

use std::collections::HashMap;
use std::env;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::integrations::{
    AdapterError, FetchedRemoteFile, RemoteFileMetadata, RemoteFilePrincipal, RemoteFileProbe,
    ZenTaoAdapter,
};
use crate::models::integration::{
    CliProbe, CreateRemoteTaskPayload, ExecutionInfo, OptionItem, RemoteTaskData, RemoteTaskPage,
    SiteConfig, SyncScope, ZenTaoContext,
};

/// 从 CLI create help 得到的默认类型；服务器可能自定义，界面会标注来源。
const DEFAULT_TASK_TYPES: &[(&str, &str)] = &[
    ("design", "设计"),
    ("devel", "开发"),
    ("request", "需求"),
    ("test", "测试"),
    ("study", "研究"),
    ("discuss", "讨论"),
    ("ui", "界面"),
    ("affair", "事务"),
    ("misc", "其他"),
];

const TASK_FIELDS: &str = "id,name,desc,status,closedReason,assignedTo,openedBy,finishedBy,closedBy,canceledBy,execution,project,story,module,type,pri,estimate,consumed,left,estStarted,deadline,realStarted,finishedDate,closedDate,canceledDate,lastEditedDate,openedDate";

#[derive(Clone, Debug)]
struct CliCommand {
    program: PathBuf,
    prefix: Vec<OsString>,
    entry: Option<PathBuf>,
}

impl CliCommand {
    fn display(&self) -> String {
        let mut parts = vec![self.program.to_string_lossy().to_string()];
        for p in &self.prefix {
            parts.push(p.to_string_lossy().to_string());
        }
        parts.join(" ")
    }
}

pub struct CliZenTaoAdapter {
    cli: Mutex<Option<CliCommand>>,
    timeout: Duration,
}

impl Default for CliZenTaoAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CliZenTaoAdapter {
    pub fn new() -> Self {
        let timeout_ms = env::var("WM_ZENTAO_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(30_000);
        Self {
            cli: Mutex::new(None),
            timeout: Duration::from_millis(timeout_ms.clamp(2_000, 300_000)),
        }
    }

    fn cli(&self) -> Result<CliCommand, AdapterError> {
        let mut guard = self.cli.lock().unwrap();
        if let Some(cli) = guard.as_ref() {
            return Ok(cli.clone());
        }
        let cli = resolve_cli()?;
        *guard = Some(cli.clone());
        Ok(cli)
    }

    fn build_command(
        &self,
        cli: &CliCommand,
        site: Option<&SiteConfig>,
        args: &[String],
    ) -> Command {
        let mut cmd = Command::new(&cli.program);
        for p in &cli.prefix {
            cmd.arg(p);
        }
        cmd.arg("--format").arg("json");
        cmd.arg("--no-input");
        cmd.arg("--assistant").arg("lizl-work-manager");
        if let Some(profile) = site.and_then(|s| s.profile_ref.as_deref()) {
            if !profile.trim().is_empty() {
                cmd.arg("--profile").arg(profile);
            }
        }
        cmd.args(args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("NO_COLOR", "1");
        cmd
    }

    fn run_raw(
        &self,
        site: Option<&SiteConfig>,
        args: &[String],
        timeout: Duration,
    ) -> Result<String, AdapterError> {
        let cli = self.cli()?;
        let mut cmd = self.build_command(&cli, site, args);
        let mut child = cmd.spawn().map_err(|e| {
            AdapterError::non_retryable(
                "CLI_SPAWN_FAILED",
                format!("无法启动禅道 CLI（{}）：{e}", cli.display()),
            )
        })?;

        let mut stdout = child.stdout.take().expect("stdout piped");
        let mut stderr = child.stderr.take().expect("stderr piped");
        let out_handle = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stdout.read_to_string(&mut s);
            s
        });
        let err_handle = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s);
            s
        });

        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        timed_out = true;
                        break child.wait().map_err(|e| {
                            AdapterError::non_retryable("CLI_WAIT_FAILED", e.to_string())
                        })?;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err(AdapterError::non_retryable(
                        "CLI_WAIT_FAILED",
                        e.to_string(),
                    ));
                }
            }
        };

        let out = out_handle.join().unwrap_or_default();
        let err = err_handle.join().unwrap_or_default();

        if timed_out {
            return Err(AdapterError::ambiguous(
                "CLI_TIMEOUT",
                format!(
                    "禅道 CLI 超过 {} ms 未返回，远端结果未知",
                    timeout.as_millis()
                ),
            ));
        }

        if !status.success() {
            let msg = sanitize(&err, 800);
            let msg = if msg.is_empty() {
                sanitize(&out, 800)
            } else {
                msg
            };
            return Err(AdapterError::new(
                "CLI_EXIT",
                format!("禅道 CLI 退出码 {}：{}", status.code().unwrap_or(-1), msg),
            ));
        }

        Ok(out)
    }

    fn run_json(&self, site: Option<&SiteConfig>, args: &[String]) -> Result<Value, AdapterError> {
        let out = self.run_raw(site, args, self.timeout)?;
        parse_json_output(&out)
    }

    fn run_json_value(
        &self,
        site: Option<&SiteConfig>,
        args: &[String],
    ) -> Result<Value, AdapterError> {
        let value = self.run_json(site, args)?;
        unwrap_envelope(value)
    }
}

impl ZenTaoAdapter for CliZenTaoAdapter {
    fn probe(&self) -> Result<CliProbe, AdapterError> {
        let cli = self.cli()?;
        // 版本用直接调用，避免 JSON 包装差异。
        let mut cmd = Command::new(&cli.program);
        for p in &cli.prefix {
            cmd.arg(p);
        }
        cmd.arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("NO_COLOR", "1");
        let output = cmd.output().map_err(|e| {
            AdapterError::non_retryable("CLI_SPAWN_FAILED", format!("无法启动 CLI：{e}"))
        })?;
        if !output.status.success() {
            return Err(AdapterError::new(
                "CLI_EXIT",
                sanitize(&String::from_utf8_lossy(&output.stderr), 500),
            ));
        }
        let version = String::from_utf8_lossy(&output.stdout).trim().to_string();

        // 用离线 help 证明能力，不访问禅道站点。
        let probes: &[(&str, &[&str])] = &[
            ("my.tasks", &["help", "my", "tasks"]),
            ("task.get", &["help", "task", "get"]),
            ("task.create", &["help", "task", "create"]),
            ("execution.list", &["help", "execution", "list"]),
            ("execution.team", &["help", "execution", "team"]),
            ("story.list", &["help", "story", "list"]),
        ];
        let mut capabilities = Vec::new();
        for (name, args) in probes {
            let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            if let Ok(value) = self.run_json(None, &argv) {
                if value.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                    capabilities.push((*name).to_string());
                }
            }
        }

        Ok(CliProbe {
            available: true,
            version: if version.is_empty() {
                None
            } else {
                Some(version)
            },
            binary: Some(cli.program.to_string_lossy().to_string()),
            entry: cli.entry.as_ref().map(|p| p.to_string_lossy().to_string()),
            capabilities,
            error: None,
        })
    }

    fn list_my_tasks(
        &self,
        site: &SiteConfig,
        _scope: &SyncScope,
        page: u32,
        page_size: u32,
    ) -> Result<RemoteTaskPage, AdapterError> {
        let args: Vec<String> = vec![
            "my".into(),
            "tasks".into(),
            "--browse-type".into(),
            "assignedTo".into(),
            "--page".into(),
            page.max(1).to_string(),
            "--page-size".into(),
            page_size.clamp(1, 1000).to_string(),
            "--fields".into(),
            TASK_FIELDS.into(),
        ];
        let data = self.run_json_value(Some(site), &args)?;
        let items = extract_items(&data)
            .into_iter()
            .map(parse_remote_task)
            .collect::<Vec<_>>();
        let (total, has_more, truncated) = extract_pagination(&data, page, page_size, items.len());
        Ok(RemoteTaskPage {
            items,
            page,
            page_size,
            total,
            has_more,
            truncated,
            raw_meta: Some(data.clone()),
        })
    }

    fn get_task(&self, site: &SiteConfig, remote_id: &str) -> Result<RemoteTaskData, AdapterError> {
        let args: Vec<String> = vec![
            "task".into(),
            "get".into(),
            "--task-id".into(),
            remote_id.to_string(),
        ];
        let data = self.run_json_value(Some(site), &args)?;
        let value = extract_single(&data).ok_or_else(|| {
            AdapterError::new("PARSE_ERROR", format!("task get 未返回任务 {}", remote_id))
        })?;
        Ok(parse_remote_task(value))
    }

    fn list_execution_tasks(
        &self,
        site: &SiteConfig,
        execution_id: i64,
        page: u32,
        page_size: u32,
    ) -> Result<RemoteTaskPage, AdapterError> {
        let args: Vec<String> = vec![
            "task".into(),
            "list".into(),
            "--execution-id".into(),
            execution_id.to_string(),
            "--browse-type".into(),
            "all".into(),
            "--page".into(),
            page.max(1).to_string(),
            "--page-size".into(),
            page_size.clamp(1, 1000).to_string(),
            "--fields".into(),
            TASK_FIELDS.into(),
        ];
        let data = self.run_json_value(Some(site), &args)?;
        let items = extract_items(&data)
            .into_iter()
            .map(parse_remote_task)
            .collect::<Vec<_>>();
        let (total, has_more, truncated) = extract_pagination(&data, page, page_size, items.len());
        Ok(RemoteTaskPage {
            items,
            page,
            page_size,
            total,
            has_more,
            truncated,
            raw_meta: Some(data.clone()),
        })
    }

    fn create_task(
        &self,
        site: &SiteConfig,
        payload: &CreateRemoteTaskPayload,
    ) -> Result<RemoteTaskData, AdapterError> {
        let mut args: Vec<String> = vec![
            "task".into(),
            "create".into(),
            "--name".into(),
            payload.name.clone(),
            "--execution-id".into(),
            payload.execution_id.to_string(),
        ];
        if let Some(v) = payload
            .task_type
            .as_deref()
            .filter(|v| !v.trim().is_empty())
        {
            args.push("--type".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload
            .assigned_to
            .as_deref()
            .filter(|v| !v.trim().is_empty())
        {
            args.push("--assigned-to".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload
            .est_started
            .as_deref()
            .filter(|v| !v.trim().is_empty())
        {
            args.push("--est-started".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload.deadline.as_deref().filter(|v| !v.trim().is_empty()) {
            args.push("--data-deadline".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload.priority {
            args.push("--pri".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload.estimate_hours {
            args.push("--estimate".into());
            args.push(format!("{v}"));
        }
        if let Some(v) = payload.module_id {
            args.push("--module".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload.story_id {
            args.push("--story".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload
            .description
            .as_deref()
            .filter(|v| !v.trim().is_empty())
        {
            args.push("--desc".into());
            args.push(v.to_string());
        }
        if let Some(v) = payload.parent_id {
            args.push("--parent".into());
            args.push(v.to_string());
        }

        let data = self.run_json_value(Some(site), &args)?;
        let value = extract_single(&data).ok_or_else(|| {
            AdapterError::ambiguous(
                "PARSE_ERROR",
                "task create 返回成功但未解析到任务编号，远端结果未知",
            )
        })?;
        Ok(parse_remote_task(value))
    }

    fn list_executions(&self, site: &SiteConfig) -> Result<Vec<ExecutionInfo>, AdapterError> {
        let args: Vec<String> = vec![
            "execution".into(),
            "list".into(),
            "--page".into(),
            "1".into(),
            "--page-size".into(),
            "1000".into(),
        ];
        let data = self.run_json_value(Some(site), &args)?;
        Ok(extract_items(&data)
            .into_iter()
            .filter_map(|v| {
                let id = get_i64(v, &["id", "executionID"])?;
                Some(ExecutionInfo {
                    id,
                    name: get_str(v, &["name", "title"]).unwrap_or_else(|| format!("执行 {id}")),
                    project: get_str(v, &["projectName", "project"]),
                    status: get_str(v, &["status"]),
                })
            })
            .collect())
    }

    fn get_context(
        &self,
        site: &SiteConfig,
        execution_id: i64,
    ) -> Result<ZenTaoContext, AdapterError> {
        let mut warnings = Vec::new();

        let team_args: Vec<String> = vec![
            "execution".into(),
            "team".into(),
            "--execution-id".into(),
            execution_id.to_string(),
        ];
        let users = match self.run_json_value(Some(site), &team_args) {
            Ok(data) => extract_items(&data)
                .into_iter()
                .filter_map(|v| {
                    let account = extract_person(v, &["account", "realname", "name"])?;
                    let label =
                        get_str(v, &["realname", "name"]).unwrap_or_else(|| account.clone());
                    Some(OptionItem {
                        value: account,
                        label,
                    })
                })
                .collect::<Vec<_>>(),
            Err(e) => {
                warnings.push(format!("无法获取执行成员：{}", e.message));
                Vec::new()
            }
        };

        let story_args: Vec<String> = vec![
            "story".into(),
            "list".into(),
            "--scope".into(),
            "executions".into(),
            "--scope-id".into(),
            execution_id.to_string(),
            "--page".into(),
            "1".into(),
            "--page-size".into(),
            "500".into(),
        ];
        let stories = match self.run_json_value(Some(site), &story_args) {
            Ok(data) => extract_items(&data)
                .into_iter()
                .filter_map(|v| {
                    let id = get_i64(v, &["id", "story"])?;
                    let title =
                        get_str(v, &["title", "name"]).unwrap_or_else(|| format!("需求 {id}"));
                    Some(OptionItem {
                        value: id.to_string(),
                        label: title,
                    })
                })
                .collect::<Vec<_>>(),
            Err(e) => {
                warnings.push(format!("无法获取执行需求：{}", e.message));
                Vec::new()
            }
        };

        let exec_args: Vec<String> = vec![
            "execution".into(),
            "get".into(),
            "--execution-id".into(),
            execution_id.to_string(),
        ];
        let modules = match self.run_json_value(Some(site), &exec_args) {
            Ok(data) => extract_array_by_key(&data, &["modules", "moduleList"])
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| {
                            let id = get_i64(v, &["id", "module"])?;
                            let name = get_str(v, &["name", "title"])
                                .unwrap_or_else(|| format!("模块 {id}"));
                            Some(OptionItem {
                                value: id.to_string(),
                                label: name,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        if modules.is_empty() {
            warnings.push("CLI 未提供执行任务模块列表，模块字段暂不可选".into());
        }

        Ok(ZenTaoContext {
            site_id: site.id.clone(),
            execution_id,
            types: DEFAULT_TASK_TYPES
                .iter()
                .map(|(v, l)| OptionItem {
                    value: (*v).into(),
                    label: (*l).into(),
                })
                .collect(),
            users,
            stories,
            modules,
            required_fields: vec!["name".into(), "executionID".into()],
            capabilities: site.capabilities.clone(),
            warnings,
            fetched_at: chrono::Utc::now().to_rfc3339(),
        })
    }

    /// 受控读取站内附件：通过官方 SDK 的 profile provider 在子进程中取登录态，
    /// token 不进入本进程、不写日志。脚本经 stdin 传入，避免临时脚本文本与路径注入。
    fn fetch_file(
        &self,
        site: &SiteConfig,
        file_id: &str,
        max_bytes: u64,
        timeout: Duration,
        profile_key: Option<&str>,
    ) -> Result<FetchedRemoteFile, AdapterError> {
        let out_path =
            std::env::temp_dir().join(format!("wm-remote-file-{}.bin", uuid::Uuid::new_v4()));
        let value = match self.run_file_helper(
            site,
            file_id,
            "download",
            max_bytes,
            timeout,
            profile_key,
            Some(&out_path),
        ) {
            Ok(value) => value,
            Err(err) => {
                remove_helper_output(&out_path);
                return Err(err);
            }
        };
        let bytes = match std::fs::read(&out_path) {
            Ok(bytes) => bytes,
            Err(e) => {
                remove_helper_output(&out_path);
                return Err(AdapterError::new(
                    "REMOTE_UNAVAILABLE",
                    format!("无法读取附件临时文件：{e}"),
                ));
            }
        };
        remove_helper_output(&out_path);
        if bytes.len() as u64 > max_bytes {
            return Err(AdapterError::non_retryable(
                "TOO_LARGE",
                format!("远端附件超过本次上限 {} 字节", max_bytes),
            ));
        }
        // 同一请求的下载主体必须与元数据校验阶段一致，不能中途换默认账号。
        if let Some(expected) = profile_key.map(str::trim).filter(|v| !v.is_empty()) {
            let principal = parse_helper_principal(&value)?;
            if principal.key != expected {
                return Err(AdapterError::non_retryable(
                    "AUTH_REQUIRED",
                    "下载主体与元数据校验主体不一致，拒绝使用",
                ));
            }
        }
        let content_type = value
            .get("contentType")
            .and_then(|v| v.as_str())
            .map(|v| v.to_string())
            .filter(|v| !v.trim().is_empty());
        Ok(FetchedRemoteFile {
            status: 200,
            content_type,
            bytes,
        })
    }

    /// 回源校验文件元数据并解析当前登录主体（每次交付缓存前都必须调用）。
    fn fetch_file_metadata(
        &self,
        site: &SiteConfig,
        file_id: &str,
        timeout: Duration,
    ) -> Result<RemoteFileProbe, AdapterError> {
        let value = self.run_file_helper(site, file_id, "metadata", 0, timeout, None, None)?;
        let principal = parse_helper_principal(&value)?;
        let metadata = parse_helper_metadata(&value, file_id)?;
        Ok(RemoteFileProbe {
            metadata,
            principal,
        })
    }
}

impl CliZenTaoAdapter {
    #[allow(clippy::too_many_arguments)]
    fn run_file_helper(
        &self,
        site: &SiteConfig,
        file_id: &str,
        mode: &str,
        max_bytes: u64,
        timeout: Duration,
        profile_key: Option<&str>,
        out_path: Option<&Path>,
    ) -> Result<Value, AdapterError> {
        let cli = self.cli()?;
        let sdk_entry = resolve_sdk_entry(&cli);

        let mut cmd = Command::new(&cli.program);
        cmd.arg("--input-type=module");
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.env("NO_COLOR", "1")
            .env("WM_FILE_MODE", mode)
            .env("WM_FILE_SITE_URL", site.base_url.trim())
            .env("WM_FILE_FILE_ID", file_id)
            .env("WM_FILE_TIMEOUT_MS", timeout.as_millis().to_string())
            .env("WM_FILE_ACCOUNT", site.account.as_deref().unwrap_or(""));
        if mode == "download" {
            cmd.env("WM_FILE_MAX_BYTES", max_bytes.to_string());
            if let Some(path) = out_path {
                cmd.env("WM_FILE_OUT", path.to_string_lossy().to_string());
            }
        }
        let explicit = profile_key
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .or_else(|| {
                site.profile_ref
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
            });
        if let Some(profile) = explicit {
            cmd.env("WM_FILE_PROFILE", profile);
        }
        if let Some(sdk) = sdk_entry {
            cmd.env("WM_FILE_SDK", sdk.to_string_lossy().to_string());
        }

        let mut child = cmd.spawn().map_err(|e| {
            AdapterError::non_retryable(
                "REMOTE_UNAVAILABLE",
                format!("无法启动附件读取进程（{}）：{e}", cli.display()),
            )
        })?;
        if let Some(mut stdin) = child.stdin.take() {
            use std::io::Write;
            let helper = include_str!("zentao_file_helper.mjs");
            let _ = stdin.write_all(helper.as_bytes());
        }

        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        let out_handle = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stdout.take(HELPER_STDOUT_LIMIT).read_to_string(&mut s);
            s
        });
        let err_handle = std::thread::spawn(move || {
            let mut s = String::new();
            let _ = stderr.take(HELPER_STDERR_LIMIT).read_to_string(&mut s);
            s
        });

        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        timed_out = true;
                        break child.wait().map_err(|e| {
                            AdapterError::non_retryable("REMOTE_UNAVAILABLE", e.to_string())
                        })?;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    let _ = child.kill();
                    return Err(AdapterError::non_retryable(
                        "REMOTE_UNAVAILABLE",
                        e.to_string(),
                    ));
                }
            }
        };
        let out = out_handle.join().unwrap_or_default();
        let err = err_handle.join().unwrap_or_default();

        if timed_out {
            return Err(AdapterError::new(
                "REMOTE_UNAVAILABLE",
                format!("读取远端附件超过 {} ms", timeout.as_millis()),
            ));
        }

        // 助手只输出一行安全 JSON（不含 token/正文）。
        let line = out
            .lines()
            .rev()
            .find(|l| l.trim_start().starts_with('{'))
            .unwrap_or("")
            .trim();
        let parsed: Option<Value> = serde_json::from_str(line).ok();
        if let Some(value) = &parsed {
            if value.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                let code = value
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("REMOTE_UNAVAILABLE");
                let message = value
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("读取远端附件失败");
                return Err(map_file_helper_error(code, message));
            }
        }
        if !status.success() {
            let msg = sanitize(&err, 300);
            return Err(AdapterError::new(
                "REMOTE_UNAVAILABLE",
                if msg.is_empty() {
                    format!("附件读取进程退出码 {}", status.code().unwrap_or(-1))
                } else {
                    msg
                },
            ));
        }
        parsed.ok_or_else(|| AdapterError::new("REMOTE_UNAVAILABLE", "附件读取进程输出无效"))
    }
}

const HELPER_STDOUT_LIMIT: u64 = 8 * 1024 * 1024; // 覆盖 5 MiB 图片 base64 + JSON 开销
const HELPER_STDERR_LIMIT: u64 = 256 * 1024;

fn remove_helper_output(out_path: &Path) {
    let _ = std::fs::remove_file(out_path);
    let _ = std::fs::remove_file(format!("{}.part", out_path.to_string_lossy()));
}

fn parse_helper_principal(value: &Value) -> Result<RemoteFilePrincipal, AdapterError> {
    let principal = value
        .get("principal")
        .and_then(|v| v.as_object())
        .ok_or_else(|| AdapterError::new("REMOTE_UNAVAILABLE", "助手未返回登录主体"))?;
    let get = |key: &str| -> Option<String> {
        principal
            .get(key)
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    Ok(RemoteFilePrincipal {
        account: get("account")
            .ok_or_else(|| AdapterError::new("REMOTE_UNAVAILABLE", "登录主体缺少 account"))?,
        server: get("server")
            .ok_or_else(|| AdapterError::new("REMOTE_UNAVAILABLE", "登录主体缺少 server"))?,
        key: get("key").ok_or_else(|| {
            AdapterError::new("REMOTE_UNAVAILABLE", "登录主体缺少完整 profile key")
        })?,
    })
}

fn parse_helper_metadata(
    value: &Value,
    requested_file_id: &str,
) -> Result<RemoteFileMetadata, AdapterError> {
    let metadata = value
        .get("metadata")
        .and_then(|v| v.as_object())
        .ok_or_else(|| AdapterError::new("REMOTE_UNAVAILABLE", "助手未返回文件元数据"))?;
    let opt = |key: &str| -> Option<String> {
        metadata
            .get(key)
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    let file_id = opt("fileId").unwrap_or_else(|| requested_file_id.to_string());
    Ok(RemoteFileMetadata {
        file_id,
        filename: opt("filename"),
        extension: opt("extension"),
        object_type: opt("objectType"),
        object_id: opt("objectID"),
    })
}

fn map_file_helper_error(code: &str, message: &str) -> AdapterError {
    let message = sanitize(message, 300);
    match code {
        "AUTH_REQUIRED"
        | "FORBIDDEN"
        | "NOT_FOUND"
        | "TOO_LARGE"
        | "UNSUPPORTED_MEDIA_TYPE"
        | "REMOTE_FILE_UNSUPPORTED"
        | "VALIDATION_ERROR" => AdapterError::non_retryable(code, message),
        _ => AdapterError::new("REMOTE_UNAVAILABLE", message),
    }
}

/// 从 CLI 入口推导官方 SDK 的绝对路径；找不到时让助手回退到裸模块解析。
fn resolve_sdk_entry(cli: &CliCommand) -> Option<PathBuf> {
    let entry = cli.entry.as_ref()?;
    let cli_dir = entry.parent()?.parent()?;
    let candidates = [
        cli_dir
            .join("node_modules")
            .join("zentao-api")
            .join("dist")
            .join("index.js"),
        cli_dir
            .parent()?
            .join("zentao-api")
            .join("dist")
            .join("index.js"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

// ---------- CLI 解析 ----------

fn resolve_cli() -> Result<CliCommand, AdapterError> {
    if let Some(bin) = env::var_os("WM_ZENTAO_BIN") {
        return from_configured_path(PathBuf::from(bin));
    }
    #[cfg(windows)]
    {
        // 1) 已知的 npm 全局安装位置
        let mut js_candidates: Vec<PathBuf> = Vec::new();
        if let Some(program_files) = env::var_os("ProgramFiles") {
            js_candidates.push(
                PathBuf::from(&program_files)
                    .join("nodejs")
                    .join("node_modules")
                    .join("zentao-cli")
                    .join("bin")
                    .join("zentao.js"),
            );
        }
        if let Some(appdata) = env::var_os("APPDATA") {
            js_candidates.push(
                PathBuf::from(&appdata)
                    .join("npm")
                    .join("node_modules")
                    .join("zentao-cli")
                    .join("bin")
                    .join("zentao.js"),
            );
        }
        for js in js_candidates {
            if js.is_file() {
                if let Some(node) = resolve_node(js.parent().and_then(|p| p.parent())) {
                    return Ok(CliCommand {
                        program: node,
                        prefix: vec![js.clone().into_os_string()],
                        entry: Some(js),
                    });
                }
            }
        }

        // 2) 从 PATH 里的 zentao.cmd 推导同目录下的 js 与 node.exe
        if let Some(cmd) = find_in_path_any(&["zentao.cmd", "zentao.bat"]) {
            if let Some(dir) = cmd.parent() {
                let js = dir
                    .join("node_modules")
                    .join("zentao-cli")
                    .join("bin")
                    .join("zentao.js");
                if js.is_file() {
                    if let Some(node) = resolve_node(Some(dir)) {
                        return Ok(CliCommand {
                            program: node,
                            prefix: vec![js.clone().into_os_string()],
                            entry: Some(js),
                        });
                    }
                }
            }
            return Err(AdapterError::non_retryable(
                "CLI_NOT_FOUND",
                format!(
                    "找到 {} 但无法定位 node 与 zentao.js；请设置 WM_ZENTAO_BIN 指向 zentao.js",
                    cmd.display()
                ),
            ));
        }

        // 3) 直接可执行文件
        if let Some(exe) = find_in_path_any(&["zentao.exe"]) {
            return Ok(CliCommand {
                program: exe.clone(),
                prefix: Vec::new(),
                entry: Some(exe),
            });
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(bin) = find_in_path_any(&["zentao"]) {
            return Ok(CliCommand {
                program: bin.clone(),
                prefix: Vec::new(),
                entry: Some(bin),
            });
        }
    }
    Err(AdapterError::non_retryable(
        "CLI_NOT_FOUND",
        "未找到禅道 CLI。请先安装 zentao-cli（npm i -g zentao-cli），或设置 WM_ZENTAO_BIN。",
    ))
}

fn from_configured_path(path: PathBuf) -> Result<CliCommand, AdapterError> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".js") {
        if !path.is_file() {
            return Err(AdapterError::non_retryable(
                "CLI_NOT_FOUND",
                format!("WM_ZENTAO_BIN 指向的文件不存在：{}", path.display()),
            ));
        }
        let node = resolve_node(path.parent()).ok_or_else(|| {
            AdapterError::non_retryable("CLI_NOT_FOUND", "找不到 node.exe，无法运行 zentao.js")
        })?;
        return Ok(CliCommand {
            program: node,
            prefix: vec![path.clone().into_os_string()],
            entry: Some(path),
        });
    }
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        let js = dir
            .join("node_modules")
            .join("zentao-cli")
            .join("bin")
            .join("zentao.js");
        if js.is_file() {
            let node = resolve_node(Some(&dir))
                .ok_or_else(|| AdapterError::non_retryable("CLI_NOT_FOUND", "找不到 node.exe"))?;
            return Ok(CliCommand {
                program: node,
                prefix: vec![js.clone().into_os_string()],
                entry: Some(js),
            });
        }
        return Err(AdapterError::non_retryable(
            "CLI_NOT_FOUND",
            "WM_ZENTAO_BIN 指向 .cmd，但无法定位 zentao.js；请直接指向 zentao.js",
        ));
    }
    Ok(CliCommand {
        program: path.clone(),
        prefix: Vec::new(),
        entry: Some(path),
    })
}

fn resolve_node(preferred_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = preferred_dir {
        let candidate = dir.join(if cfg!(windows) { "node.exe" } else { "node" });
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    find_in_path_any(if cfg!(windows) {
        &["node.exe", "node"]
    } else {
        &["node"]
    })
}

fn find_in_path_any(names: &[&str]) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn sanitize(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    let mut out: String = trimmed.chars().take(max).collect();
    if trimmed.chars().count() > max {
        out.push('…');
    }
    out
}

fn parse_json_output(stdout: &str) -> Result<Value, AdapterError> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(AdapterError::new("PARSE_ERROR", "禅道 CLI 没有输出 JSON"));
    }
    let start = trimmed
        .find(|c| c == '{' || c == '[')
        .ok_or_else(|| AdapterError::new("PARSE_ERROR", "禅道 CLI 输出不是 JSON"))?;
    let candidate = &trimmed[start..];
    let mut de = serde_json::Deserializer::from_str(candidate);
    let value = Value::deserialize(&mut de).map_err(|e| {
        AdapterError::new(
            "PARSE_ERROR",
            format!(
                "无法解析禅道 CLI JSON：{e}；输出片段：{}",
                sanitize(candidate, 400)
            ),
        )
    })?;
    Ok(value)
}

fn unwrap_envelope(value: Value) -> Result<Value, AdapterError> {
    if let Some(ok) = value.get("ok").and_then(|v| v.as_bool()) {
        if !ok {
            let msg = value
                .get("error")
                .and_then(|e| {
                    e.get("message")
                        .and_then(|m| m.as_str())
                        .or_else(|| e.as_str())
                })
                .or_else(|| value.get("message").and_then(|m| m.as_str()))
                .unwrap_or("禅道 CLI 返回 ok=false");
            return Err(AdapterError::non_retryable("REMOTE_ERROR", msg.to_string()));
        }
        if let Some(data) = value.get("data") {
            return Ok(data.clone());
        }
        return Ok(value);
    }
    Ok(value)
}

fn extract_items(value: &Value) -> Vec<&Value> {
    if let Some(arr) = value.as_array() {
        return arr.iter().collect();
    }
    if let Some(arr) = extract_array_by_key(
        value,
        &["tasks", "list", "items", "records", "rows", "data"],
    ) {
        return arr.iter().collect();
    }
    // 兜底：递归找第一个“对象数组”（常见于 {data:{list:[...]}} 的变体）。
    if let Some(arr) = find_first_object_array(value, 0) {
        return arr.iter().collect();
    }
    Vec::new()
}

fn extract_single(value: &Value) -> Option<&Value> {
    if value.is_object() && (value.get("id").is_some() || value.get("name").is_some()) {
        return Some(value);
    }
    let items = extract_items(value);
    items.into_iter().next()
}

fn extract_array_by_key<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Vec<Value>> {
    for key in keys {
        if let Some(arr) = value.get(*key).and_then(|v| v.as_array()) {
            return Some(arr);
        }
    }
    None
}

fn find_first_object_array<'a>(value: &'a Value, depth: usize) -> Option<&'a Vec<Value>> {
    if depth > 4 {
        return None;
    }
    match value {
        Value::Array(arr) => {
            if arr.iter().any(|v| v.is_object() && v.get("id").is_some()) {
                return Some(arr);
            }
            for v in arr {
                if let Some(found) = find_first_object_array(v, depth + 1) {
                    return Some(found);
                }
            }
        }
        Value::Object(map) => {
            for v in map.values() {
                if let Some(found) = find_first_object_array(v, depth + 1) {
                    return Some(found);
                }
            }
        }
        _ => {}
    }
    None
}

fn extract_pagination(
    data: &Value,
    page: u32,
    page_size: u32,
    item_count: usize,
) -> (Option<u64>, bool, bool) {
    let pager = data
        .get("pager")
        .or_else(|| data.get("pagination"))
        .or_else(|| data.get("pageInfo"))
        .unwrap_or(&Value::Null);

    let total = get_u64_from(pager, &["recTotal", "total", "totalCount", "count"])
        .or_else(|| get_u64_from(data, &["total", "totalCount", "recTotal"]));
    let page_total = get_u64_from(pager, &["pageTotal", "totalPages", "pages"])
        .or_else(|| get_u64_from(data, &["pageTotal", "totalPages"]));
    let explicit_more = data
        .get("hasMore")
        .or_else(|| pager.get("hasMore"))
        .and_then(|v| v.as_bool());
    let truncated = data
        .get("truncated")
        .or_else(|| pager.get("truncated"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let has_more = explicit_more
        .or_else(|| page_total.map(|pt| page as u64 > 0 && (page as u64) < pt))
        .unwrap_or(item_count > 0 && item_count >= page_size as usize);
    (total, has_more, truncated)
}

fn get_str(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = value.get(*key) {
            if let Some(s) = v.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
            if let Some(n) = v.as_i64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn get_i64(value: &Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(v) = value.get(*key) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.parse::<i64>() {
                    return Some(n);
                }
            }
            if let Some(o) = v.get("id").and_then(|x| x.as_i64()) {
                return Some(o);
            }
        }
    }
    None
}

fn get_f64(value: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(v) = value.get(*key) {
            if let Some(n) = v.as_f64() {
                return Some(n);
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.parse::<f64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn get_u64_from(value: &Value, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(v) = value.get(*key) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// 人员字段可能是字符串账号、对象 {account, realname} 或嵌套对象。
fn extract_person(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = value.get(*key) {
            if let Some(s) = v.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
            if let Some(account) = v.get("account").and_then(|x| x.as_str()) {
                if !account.trim().is_empty() {
                    return Some(account.to_string());
                }
            }
            if let Some(id) = v.get("id").and_then(|x| x.as_i64()) {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn parse_remote_task(value: &Value) -> RemoteTaskData {
    RemoteTaskData {
        id: get_str(value, &["id", "task", "taskID"]).unwrap_or_default(),
        title: get_str(value, &["name", "title"]).unwrap_or_default(),
        description: get_str(value, &["desc", "description"]),
        status: get_str(value, &["status", "taskStatus"]).unwrap_or_else(|| "unknown".into()),
        closed_reason: get_str(value, &["closedReason"]),
        assigned_to: extract_person(value, &["assignedTo"]),
        opened_by: extract_person(value, &["openedBy"]),
        finished_by: extract_person(value, &["finishedBy"]),
        closed_by: extract_person(value, &["closedBy"]),
        canceled_by: extract_person(value, &["canceledBy"]),
        execution_id: get_i64(value, &["execution", "executionID"]),
        project_id: get_i64(value, &["project", "projectID"]),
        story_id: get_i64(value, &["story", "storyID"]),
        module_id: get_i64(value, &["module", "moduleID"]),
        task_type: get_str(value, &["type"]),
        priority: get_i64(value, &["pri", "priority"]).map(|v| v as i32),
        estimate: get_f64(value, &["estimate"]),
        consumed: get_f64(value, &["consumed"]),
        left: get_f64(value, &["left"]),
        est_started: get_str(value, &["estStarted"]),
        deadline: get_str(value, &["deadline"]),
        real_started: get_str(value, &["realStarted"]),
        finished_date: get_str(value, &["finishedDate"]),
        closed_date: get_str(value, &["closedDate"]),
        canceled_date: get_str(value, &["canceledDate"]),
        last_edited_date: get_str(value, &["lastEditedDate"]),
        opened_date: get_str(value, &["openedDate"]),
        web_url: get_str(value, &["webUrl", "url", "link"]),
        raw: value.clone(),
    }
}

/// 测试/诊断用：暴露当前解析到的 CLI 路径。
pub fn cli_display() -> Result<String, AdapterError> {
    Ok(resolve_cli()?.display())
}

impl CliZenTaoAdapter {
    /// 设置页“测试连接”时探测站点版本（执行 `execution list` 会触网；
    /// 只在用户明确点击时调用）。
    pub fn probe_site(&self, site: &SiteConfig) -> Result<Value, AdapterError> {
        let args: Vec<String> = vec![
            "execution".into(),
            "list".into(),
            "--page".into(),
            "1".into(),
            "--page-size".into(),
            "1".into(),
        ];
        self.run_json_value(Some(site), &args)
    }
}

/// 供服务层构造空的远端原始对象。
pub fn empty_raw() -> Value {
    Value::Object(serde_json::Map::new())
}

/// 把 CLI 元素数组按 id 建索引（诊断用）。
pub fn index_by_id(items: &[Value]) -> HashMap<String, Value> {
    let mut map = HashMap::new();
    for item in items {
        if let Some(id) = get_str(item, &["id"]) {
            map.insert(id, item.clone());
        }
    }
    map
}
