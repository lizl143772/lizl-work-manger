use work_manager_mcp::{load_config, run_stdio_bridge};

fn main() {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                if let Some(path) = args.next() {
                    std::env::set_var("WM_MCP_CONFIG", path);
                }
            }
            "--help" | "-h" => {
                eprintln!(
                    "work-manager-mcp：lizl 工作管理应用 MCP 的 stdio 桥。\n\
                     不打开数据库；通过本机 loopback HTTP 连接正在运行的应用。\n\
                     配置：环境变量 WM_MCP_URL + WM_MCP_TOKEN，或 WM_MCP_CONFIG 指向 mcp.json，\n\
                     默认 %APPDATA%\\com.lizl.workmanager\\mcp.json。"
                );
                return;
            }
            _ => {
                eprintln!("忽略未知参数：{arg}");
            }
        }
    }

    let config = match load_config() {
        Ok(c) => Some(c),
        Err(err) => {
            // 不把错误当协议消息；每个请求会得到 APP_UNAVAILABLE。
            eprintln!("[work-manager-mcp] {err}");
            None
        }
    };
    if let Err(e) = run_stdio_bridge(config) {
        eprintln!("[work-manager-mcp] stdio 桥异常退出：{e}");
        std::process::exit(1);
    }
}
