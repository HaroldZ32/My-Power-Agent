# GitHub 工程流程

此仓库采用基于 `develop` 集成、`main` 正式发布的分支模型：`develop` 承接日常开发与修复，`main` 仅在发版或紧急热修时合入并作为发布标签基线。

| 分支 | 用途 |
| --- | --- |
| `feature/<slug>` | 单个功能，从 `develop` 开出，通过 PR 合入 `develop` |
| `fix/<slug>` | 单个缺陷，从 `develop` 开出，通过 PR 合入 `develop`，附复现和验证证据 |
| `hotfix/<slug>` | 已发布版本的紧急修复，从 `main` 开出，通过 PR 合入 `main` 并回合并到 `develop` |
| `release/vX.Y.Z` | 发布准备，从 `develop` 开出，核对版本和兼容性后通过 PR 合入 `main` 并回合并到 `develop` |
| `develop` | 日常集成分支，汇总已审阅并通过 CI 的功能与修复 |
| `main` | 正式发布分支，作为 `vX.Y.Z` 发布标签的基线 |

## 日常检查与并行开发

- 日常 CI 在针对 `develop`、`release/**`、`main` 的 PR、合并队列、手动运行和 `main` 推送时触发。开发分支推送及合入 `develop` 后不再重复构建。同一 PR 更新会取消过期运行，不同 PR 可以同时验证。
- Linux 的 `lint` 与 `test` 并行运行。全量流程中前者检查格式和 Clippy，后者执行离线判分、完整 Rust 测试和离线首页冒烟。合入 `main` 的 PR 和合并队列使用 `verify (ubuntu-latest)` 汇总两项结果。按工具链、任务和依赖版本分别缓存 Cargo 依赖。日常 CI 将 release 优化级别调为 0，本地合入前按 [AGENT.md](../AGENT.md#verification) 执行原始优化配置验证。
- macOS 只用于 `release/**` 到 `main` 的候选发布检查及正式 Release 工作流。`main` 的现有 `verify (macos-latest)` 检查名保留。热修复和合并队列将该检查标记为跳过，不分配 macOS 执行器。合并队列按提交 SHA 隔离并发组。发布包仍使用完整优化。
- 仅当目标为 `develop` 且检出的合并提交与 PR 两端匹配时，按相对基线的完整差异选择快速检查。只新增或修改 `docs/` 下的 Markdown、只新增 `tests/e2e/` 下的 `*_parity.py` 或 `*_test.py`，以及这些改动的组合，运行差异空白检查、Python 编译与离线单元测试。修改已有脚本、删除、重命名、混入其他文件或无法确认范围时走全量检查。独立验收脚本的实际运行结果仍需在 PR 中提供。
- 互不依赖的功能从同一 `develop` 提交分别创建分支及工作树，例如 `git worktree add -b feature/home-a ../mpa-home-a develop`。每棵工作树使用自己的默认 `target` 与临时状态。不要在任务之间共享写入中的构建目录或凭据。并行提交 PR，接口有依赖时先合入公共接口，在最新集成结果上重新验证。
- 回环矩阵支持 `MPA_E2E_JOBS=4 bash tests/e2e/team_matrix.sh protocol`。参见[当前分组和旧用例处理](matter-transport.zh-CN.md)。旧分组中的固定对话会列为未运行，整组返回非零。默认最多并行四个独立场景，设为 1 可逐个复查。每个场景内部保留原有时序。设置 `MPA_E2E_REPORT` 指定未使用的 JSON 文件路径可保存各项首跑退出码与耗时。任何一项失败都会令整批失败。真实付费模型独立验收不进入此队列。

PR 模板要求填写变更、验证和兼容性记录。分支前缀用于实际任务分支。

## 发布

发布时在 `release/vX.Y.Z` 分支同步 `Cargo.toml`、`Cargo.lock`、`plugins/codex/.codex-plugin/plugin.json`、`plugins/agy/plugin.json` 和 `plugins/pi/package.json` 的版本。同步核对 `plugins/pi/extensions/agent-channel.js` 中读取包信息失败时使用的备用版本。合并发布 PR 到 `main` 后，从对应的 `main` 提交创建并推送带注释的 `vX.Y.Z` 标签，再将发布提交回合并到 `develop`。Release 工作流会验证标签及版本，构建 Linux 和 macOS 的二进制与插件配置包，生成 SHA-256 校验文件并创建 GitHub Release 草稿。审阅草稿后再发布。

如果构建失败且发布工作流已在 `main` 修复，可用 `gh workflow run release.yml --ref main -f tag=vX.Y.Z` 重建未发布的草稿。工作流校验原标签，按标签对应的提交构建，上传前再次核对标签对象。无需删除或移动标签。
