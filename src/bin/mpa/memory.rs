use super::*;
use agent_channel::memory::service::ConfigTestRequest;
use std::io::{self, IsTerminal};

pub(super) async fn run(args: &[&str]) -> Result<()> {
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    if matches!(args, ["--help" | "-h" | "help"]) {
        println!("{}", tr("mpa memory         Open memory settings or show status in a noninteractive terminal\nmpa memory status  Show memory configuration\nmpa memory test    Test enabled models with sample data. Charges may apply.", "mpa memory         打开记忆设置。非交互终端显示状态\nmpa memory status  查看记忆模型配置\nmpa memory test    用示例数据测试已启用的模型，可能产生费用"));
        return Ok(());
    }
    if !matches!(args, [] | ["status" | "--check" | "test"]) {
        return Err(tr(
            "Run mpa memory --help for usage.",
            "请运行 mpa memory --help 查看用法。",
        )
        .into());
    }
    let client = options()?.connect_client().await?;
    if args.is_empty() && interactive {
        return agent_channel::tui::run_connected_tui(client)
            .await
            .map_err(|e| e.to_string());
    }
    let cfg = client.get_config().await?;
    let settings = cfg.consolidation;
    if args == ["test"] {
        if !cfg.llm.enabled && !cfg.embedding.enabled {
            return Err(tr(
                "No models enabled. Configure one in mpa memory.",
                "没有启用模型。请先运行 mpa memory 配置。",
            )
            .into());
        }
        let report = client
            .test_config(&ConfigTestRequest {
                target: Some(
                    match (cfg.llm.enabled, cfg.embedding.enabled) {
                        (true, true) => "both",
                        (true, false) => "llm",
                        _ => "embedding",
                    }
                    .into(),
                ),
                draft: None,
            })
            .await?;
        for r in report.results {
            println!(
                "{}  {}  {}  {} ms",
                r.target,
                r.model,
                if r.ok {
                    tr("passed", "通过")
                } else {
                    tr("failed", "失败")
                },
                r.latency_ms
            );
        }
        if !report.ok {
            return Err(tr(
                "Check the model, address and API key in mpa memory.",
                "请在 mpa memory 中核对模型、地址和密钥。",
            )
            .into());
        }
        return Ok(());
    }
    let flag = |b| {
        if b {
            tr("on", "开启")
        } else {
            tr("off", "关闭")
        }
    };
    let model = |b, name: String| if b { name } else { tr("off", "关闭").into() };
    println!(
        "{}",
        msg!(
            "Memory directory  {}",
            "记忆目录  {}",
            cfg.storage.resolved_data_dir
        )
    );
    println!(
        "{}",
        msg!(
            "Auto-capture  {}    Auto-recall  {}    Recall budget  {} ms",
            "自动采集  {}    自动召回  {}    召回预算  {} ms",
            flag(settings.auto_capture),
            flag(settings.auto_recall),
            settings.recall_timeout_ms
        )
    );
    println!(
        "{}",
        msg!(
            "Resident sessions  LLM {}    Embeddings {}",
            "常驻会话  LLM {}    嵌入 {}",
            model(cfg.llm.enabled, cfg.llm.model),
            model(cfg.embedding.enabled, cfg.embedding.model.clone())
        )
    );
    println!(
        "{}",
        tr(
            "Run mpa memory to configure models or mpa memory test to test enabled services.",
            "运行 mpa memory 配置模型，mpa memory test 测试已启用的服务。"
        )
    );
    Ok(())
}
