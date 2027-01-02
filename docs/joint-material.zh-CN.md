# 本机对照跨项目候选材料

[共同安排](shared-arrangements.zh-CN.md)的联合检查可在本机预览确切范围，再由原用户选择是否读档对照。此步骤仅回答选定材料与用户持有的预期摘要是否一致。即使全部匹配，回执也保留 `reviewed=false` 和 `accepted=false`。经理原派工票只证明核验项目的原根单获批。成员执行本次联合检查、负责人审查、正式版沿用、逐项签收与发布都需要各自的证据。

## 启用范围

默认关闭。隔离守护进程同时将 `MPA_SHARED_ARRANGEMENTS`、`MPA_JOINT_READINESS`、`MPA_VERSION_EVIDENCE`、`MPA_PUBLICATION_PREVIEW` 和 `MPA_JOINT_MATERIAL` 设为 `on`。取消最后一项后重启，即可单独关闭对照。没有后台派工、自动续期或新增待处理事项。原单与各方的授权仍走现有入口。

请求只走本机用户管理套接字的 `POST /api/v1/projects/{name}/work`，路径选择核验项目。带令牌的远程入口、设备接口和模型工具均不能调用。当前支持另设只读核验目标、唯一合格成员、合格负责人、两个以上仍可核对的候选，以及各方对该步骤和环境的有效授权。核对真实参与记录、身份和任职。原安排不可完整核权时整组停止读取，其他独立工作仍可继续。

## 先预览，再明确选择

若只允许总经理在原批次选定的核验组做本机对照，还需开启 `MPA_MANAGER_VERIFICATION=on`，在预览与对照两次请求中都提供 `required_verifier` 对象。将预览中接收人的 `step_id`、`step_version`、`member`、`leader` 原样填入。启用此限制时必须重新取得预览和授权摘要。只读步骤须处于 `READY`，没有在途运行、既有交付或身份冲突。若经理的选择、任职、执行环境或步骤版本变化，旧摘要失效。此选项只收紧本机对照的范围，并不授权派工或向核验组发送材料。省略该对象时沿用原有的对照流程。

1. 提交 `action=relation.joint.preview`。指定原锚点 `assignment_ref`、`revision`、`operation_id`、当前 `arrangement_revision`、从零计的 `check_index`、核验项目实例 `expected_instance` 和毫秒时间戳 `expires_ms`。有效期最多 15 分钟，并受经理任期和各项采用期限限制。
2. 同一请求的 `inputs` 按顺序列出全部必要来源。每项含 `assignment_ref`、`selections` 和预先独立保存的 `expected_digest`。每个选择含相对文件名 `path` 和 `projection`。其中 `kind=text` 选择整份 UTF-8 文本，`kind=json` 附 `fields` 选择字段，`kind=csv` 附 `columns` 选择列。每个来源最多 16 个文件，每个文件最多 512 KiB，总计最多 2 MiB。解析器拒绝含糊的名称、非法格式和超限材料，不执行交付代码。
3. 用户核对预览中的来源、版本、读取范围、目的、接收人、执行环境与期限。若同意每个提供方和接收方的确切范围，保留原请求字段，改用 `action=relation.joint.compare`，原样附上 `authorization_digest`、`provider_approvals` 和 `recipient_approval`。预览无文件读取。上述字段仅绑定本次选择，不能凭摘要取得权限。有效期内每次显式重查仍需完整核权。

预期摘要的格式为 `mpa-material-v1-sha256`。按选择次序计算每份投影内容的 SHA-256 小写十六进制摘要。再对格式名、类型化选择数组、内容摘要数组组成的三元素数组做紧凑 UTF-8 JSON 序列化，取同种摘要。字段顺序和内容编码见[投影实现](../src/snapshot/material.rs)及[回归样本](../src/snapshot/material/tests.rs)。预期应来自独立答案，不能拿观测值当作合格标准。

## 结果与失效

每次读取固定归档前后及返回结果前，服务重新核对整组。工作目录的后来编辑不会替代已固定归档。一项失效就丢弃本次整组结果。材料有效但内容不同会返回 `state=observed`、整体和逐项的 `matches`，以及来源引用、工单版本和观测摘要。回执不含文件内容、私有路径或逐文件摘要，不送给模型。用户可据差异决定如何返工。此操作不写入签收、发布或联合核验通过记录。
