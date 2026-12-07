//! 可选：验证真实安装的官方 CLI 探测路径（离线 help，不读取凭据、不访问站点）。
//! 默认忽略，避免在未安装 zentao-cli 的机器上失败；本机验收用
//! `cargo test -p todo-core --test cli_probe -- --ignored` 显式运行。

use todo_core::integrations::zentao::CliZenTaoAdapter;
use todo_core::ZenTaoAdapter;

#[test]
#[ignore = "requires installed zentao-cli; run with --ignored"]
fn probes_installed_cli_offline_help() {
    let adapter = CliZenTaoAdapter::new();
    let probe = adapter.probe().expect("CLI 探测应成功");
    assert!(probe.available, "CLI 应可用");
    assert!(probe.version.is_some(), "应读出 CLI 版本");
    assert!(
        probe.capabilities.iter().any(|c| c == "task.create"),
        "离线 help 应证明 task.create 能力: {:?}",
        probe.capabilities
    );
    assert!(
        probe.capabilities.iter().any(|c| c == "my.tasks"),
        "离线 help 应证明 my.tasks 能力: {:?}",
        probe.capabilities
    );
    // 不输出 binary/entry 的完整私人路径以外的东西；这里只做存在性检查。
    assert!(probe.binary.is_some());
}
