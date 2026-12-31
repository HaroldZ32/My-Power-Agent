# M79 首页收件验证

## 开工基线

2026-12-31，使用 [develop 931a4d7c182172314a3f6c55d3b36e73d831c554](https://github.com/HaroldZ32/My-Power-Agent/commit/931a4d7c182172314a3f6c55d3b36e73d831c554)。以下结果属于开工基线，不能替代 M79 出关验收。

- B-01　[PR #361](https://github.com/HaroldZ32/My-Power-Agent/pull/361) 从 126fa923 移植 ea227afe 和 3e9b8a23，分别对应 994b7279 和 102b5210。Antigravity 已批准 102b5210。[CI](https://github.com/HaroldZ32/My-Power-Agent/actions/runs/52915652840) 通过。合并提交与受审提交的文件树均为 d124fffa6596f861e10ea78c8f6f0a3f37279632。另核实 [PR #360](https://github.com/HaroldZ32/My-Power-Agent/pull/360) 的 7c3e26d5 在祖先链中。
- B-02　终端和守护进程 0.7.1，个人消息协议 2，最低邮箱写入版本 60。[收件与队列](https://github.com/HaroldZ32/My-Power-Agent/blob/931a4d7c182172314a3f6c55d3b36e73d831c554/src/store/work/personal.rs#L378-L491)、[负责人校验](https://github.com/HaroldZ32/My-Power-Agent/blob/931a4d7c182172314a3f6c55d3b36e73d831c554/src/store/work/personal/requests/v2.rs#L190-L240)。release 二进制的 SHA-256 分别为 `9e549789fcd48a9f4dbfcc21f942ca6d8e4a5e75d6c5e68afbf1c78ab95024d2` 和 `4a4916f4c8ae653e8a7b3b8598cd275029bae367ad8a391e2a5461c92417a475`。
- B-03　相同源码的格式检查、release Clippy（63.07 秒）、release 全量测试（350.95 秒）通过。1565 项通过，2 项按原配置忽略，分别需要独立快照和真实子代理。涵盖项目状态、换任后空页、任期可见性与任免回执、审批重放和席位续选。

## 隔离复现与存量排查

两次均使用独立临时目录、真实中文首页和 Codex 0.180.0，模型为 gpt-6.3-astra。复用 [终端](../tests/e2e/terminal_lab.py) 和 [快照检查](../tests/e2e/home_delivery.py)，增加组织级 L2 总经理。独立出题 Agent 现场生成两条不同的用户输入，事先核对意图和可见事实。以下秒数从终端提交开始，按约 250 毫秒间隔观察，不能用于收件分位数。两场历史查询、发布和 Git 授权均为零。

| 场景 | 首次阻塞与实效 |
|---|---|
| 空项目，先安排两人再修复 | 10.09 秒记录 leader_not_appointed。13.79 秒原回合结束。经理尝试、审批、根单均为零。此处仍缺签发前的经理规划 |
| 现成团队，V09 快照 | 9.55 秒出现 invalid_goal_fields。未追加用户输入，14.32 秒经理尝试已发送，25.46 秒唯一根单已运行。5 次运行、2 张子单验收，185.43 秒根单提交，193.93 秒看到一份完成的报告。独立读取快照验证仅 answer.py 的目标值改变、原件未变。此次未复现旧超时 |

V27 仅复查经理协调角色。Codex 0.180.0、Pi 1.10.0、DSH 0.3.0-rc.5 的目录及本人身份分别在 0.50、1.04、1.82 秒通过。AGY 1.6.7 首次 10.65 秒被拒，未取得身份回执。诊断复现发现调用指向全局插件的同名工具。仅隔离宿主配置并保留本次登录能力，独立新题在 20.32 秒通过，目录仅含 whoami 和 manager_submit。未放宽中继许可。原始失败现场没有记录服务名，不能据此断定历史失败原因。常驻角色负例尚未覆盖。

## 新版首页操作

同一收件人按顺序发送。F4 确认按原封包重试或继续，F5 确认丢弃已拒绝或已知未发的队首。丢弃后剩余消息暂停，结果不明不能丢弃。待发原文与附件路径保存在当前用户的 `~/.local/state/my-power-agent/outbox/`，按本地套接字和收件身份隔离，队列文件权限为 0600。收件或丢弃后移除相应内容。确认收件不代表已读、已派单或已完成。
