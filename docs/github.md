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

CI 检查 Linux 和 macOS 上的格式、Clippy 和端到端测试。PR 模板要求填写变更、验证和兼容性记录。分支前缀用于实际任务分支。

发布时在 `release/vX.Y.Z` 分支同步 `Cargo.toml`、`Cargo.lock`、`plugins/codex/.codex-plugin/plugin.json`、`plugins/agy/plugin.json` 和 `plugins/pi/package.json` 的版本。同步核对 `plugins/pi/extensions/agent-channel.js` 中读取包信息失败时使用的备用版本。合并发布 PR 到 `main` 后，从对应的 `main` 提交创建并推送带注释的 `vX.Y.Z` 标签，再将发布提交回合并到 `develop`。Release 工作流会验证标签及版本，构建 Linux 和 macOS 的二进制与插件配置包，生成 SHA-256 校验文件并创建 GitHub Release 草稿。审阅草稿后再发布。

如果构建失败且发布工作流已在 `main` 修复，可用 `gh workflow run release.yml --ref main -f tag=vX.Y.Z` 重建未发布的草稿。工作流校验原标签，按标签对应的提交构建，上传前再次核对标签对象。无需删除或移动标签。
