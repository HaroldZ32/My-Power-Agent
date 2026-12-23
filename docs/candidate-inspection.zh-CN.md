# 在工单内核对源码和测试证据

按需会话里的 `project_candidate` 按本次运行的身份和工单选择版本。成员可以查阅分配给自己的输入。负责人还可用 `order_id` 打开当前目标下已提交或已验收的直接子单。工具读取本机 Hub 中的 Git 对象或项目快照，不接受任意提交号、绝对路径或其他项目的快照标识。工作区尚未提交的文件不会出现。

例如，负责人核对登录修复时可以依次调用以下几种查询。

| 参数 | 结果 |
| --- | --- |
| `{"action":"evidence","order_id":"WO-example"}` | 交付人、版本、交付运行、原始自测说明和可用的复验记录 |
| `{"action":"diff","order_id":"WO-example","version":7}` | 与这次交付的输入相比，哪些文件新增、修改或删除 |
| `{"action":"diff","order_id":"WO-example","version":7,"path":"src/login.py"}` | 增删的行、行号及文字。删除行使用基线行号，新增行使用候选行号 |
| `{"action":"tree","order_id":"WO-example","path":"src"}` | 目录下普通文件和可执行标记 |
| `{"action":"file","order_id":"WO-example","version":7,"side":"baseline","path":"src/login.py"}` | 对照修改前的内容。省略 `side` 读取候选 |

按首次返回的 `version` 继续查询，以免分页时混入新提交。文件列表或逐行结果在 `data.items` 中。每页默认 40 项，`limit` 允许 1 到 100。把 `next` 作为下一次的 `offset`，直到它为空。单行最多显示 2,048 字节，长行与还有后续页时会标注 `truncated`。较大的差异可能以整段替换显示。文本只支持 512 KiB 内的 UTF-8 文件。二进制、符号链接、排除目录和异常路径不提供文本。Git 目录索引上限为 16 MiB 和 50,000 个可见文件。看不全时应说明局限，请成员补充可核对的依据。

打开子单后，用返回的 `review_ref` 随该子单的 `accept` 或 `rework` 一起提交。引用已验收的子单时，可在顶层 `review_refs` 内按子单编号传递。服务在读取前后及整批提交前复核。换人、返工、版本变化和无效引用会使旧审核失效。没有传引用的旧客户端仍受领取时的版本约束。收到 `stale_child_review` 时应重新打开交付。打开文件的回执本身不代表审核通过。

## 安排另一名成员复验

0 号在受管目标上指定 `require_independent: true` 后，单凭作者自测无法提交目标。负责人可按下列方式指定验证者。

* **Git**　先验收修改，再创建同一目标下的无写入范围子单。用 `verify_order` 和 `verify_run` 指向该子单及它的 `delivery_run`，将 `independent` 设为 `true`。验证者得到该提交的干净副本，没有作者工作区内的其他文件、Git 仓库或推送工具。负责人最终提交的提交号必须与通过复验的版本一致。
* **快照**　在 `integrate` 里给出 `orders`、`verifier`、`checks` 和 `independent: true`。系统对集成后的快照派发复验，核对作者、冲突处理人、验证者和交付依据。返工后重新验收并复验。

复验人和候选版本在派单时绑定。对 Git 或快照复验单直接执行 `reassign` 会返回 `reissue_verification_required`，原单保留。需要换人时，先等本轮执行结束，取消未结复验单。Git 工程重新指定已验收子单及其交付运行，快照工程重新发起 `integrate`。选择新的复验人，核对新单、作者和候选版本，再审核这次的测试证据。

验证者在只读源码副本中运行检查，构建输出放在 `target/`。Git 复验和快照运行各自使用独立的临时目录。默认关闭 Python 字节码写入，Python、pip、npm 和 Node 的缓存路径都在候选之外。直接在 Git 复验的源码树内创建 `__pycache__/` 等目录仍会导致 `verification_tree_changed`。

返回实际命令和结果，例如 `{"action":"submit","passed":true,"evidence":"python3 -B -m unittest，8 项通过"}`。无法执行时说明阻塞原因。系统在宿主停止后再次比较文件树。复验仍需负责人审核，正式版本仍由 0 号决定。文件权限和结果核对不能代替宿主对命令与网络的隔离。
