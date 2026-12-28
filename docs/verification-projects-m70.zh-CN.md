# V12 工程、Git 与快照对照

[操作目录](secretary-actions-m64-m70.zh-CN.md) · [验证脚本](../tests/e2e/project_action_parity.py)

Linux，Pi 1.10.0，release 构建。每组各建两套临时工作区，分别从 0 号管理接口或 CLI、默认首页终端办理。首页用真实 Pi 及 MCP 通道，回环服务按脚本选工具。没有发往真实模型的请求，所有 Git 操作仅在一次性本机仓库和私有项目仓库间进行。

| 分组 | 决策数 | 核验内容 |
|---|---:|---|
| `intake` · O20 | 1 | 将含忽略文件的目录接入工作区。对照第一版快照根、状态、版本、空任职与空队列，检查源文件逐字节未变。 |
| `lifecycle` · O21、O22 | 5 | 从含未提交修改的 Git 目录创建工程，两侧明确只取已提交 HEAD。暂停使待办显示 LOCKED 和 project_paused，恢复后回到 READY，中止使其变为 CANCELLED。强制删除移除托管目录，保留人员、源目录和相似名称的另一个工程。 |
| `git_actions` · O23 | 4 | 将私有工作分支应用为新分支、合并到已有分支、撤销尚未执行的授权、核对已完成操作。对照来源提交、目标引用、各分支文件树、收据、操作记录和当前检出内容。 |
| `restore` · O47 | 1 | 通过相同的工程流程完成五次工作调用和独立验证，晋升至正式第二版。分别用管理接口和首页从第一版恢复，验证新增第三版，第一、二版保留，第三版根与第一版一致。 |

每次首页办理另测错误审查标识与版次、拒绝后尝试批准、暂缓后关闭拟办并重启、恢复拟办后撤权、批准后的重放。对照原操作目标、状态及平台回执。新建项目测试通过管理接口 `head_only=true` 指定与首页一致的选项，`mpa_project new` 的默认行为会拒绝未提交修改。

该组共 11 次成对决策。跨工程比较允许实例标识、提交时间和收据编号不同，同一工程内核对实际标识。版本恢复前的建场使用现有 `goal_chat.integrated`，只计恢复决定。Git 核对使用已成功的操作，未模拟远端丢失响应。自然语言独立选工具、真人试用及其他目录动作另计。

## 复测

从仓库根目录执行，需要 tmux、本机套接字和回环服务。以下四组也可以并行运行，各自使用临时工程。

```sh
cargo build --locked --release --bins
python3 -B tests/e2e/project_action_parity.py intake
python3 -B tests/e2e/project_action_parity.py lifecycle
python3 -B tests/e2e/project_action_parity.py git_actions
python3 -B tests/e2e/project_action_parity.py restore
```

省略分组名可依次执行四组。
