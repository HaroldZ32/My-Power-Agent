# M79 · V27 常驻角色

受理前基线为 [develop 7d39d692](https://github.com/HaroldZ32/My-Power-Agent/commit/7d39d692311a02757d29cff792fb6bb8a82c6e66)，邮箱最低写入版本 60。四组复用该版 release 程序，agent-channel 的 SHA-256 为 `cf68ed2ba3d0630d8d0cf19c0a7c8fa916c03ecebc5758c7308623bb686bfd44`。后续工具目录或运行时变化需要在相应候选重新取证。

## 复验

在仓库根目录准备同一版的 release 二进制。仅在已准许使用本机 AGY 登录态时运行最后一行。其余三项使用临时配置。

```sh
cargo build --locked --release --bins
python3 -B -m unittest discover -s tests/e2e -p 'v27*_test.py'
python3 -B tests/e2e/v27_roles.py codex --host "$(command -v codex)"
python3 -B tests/e2e/v27_roles.py dsh --host "$(command -v dsh)" --node "$(command -v node)"
python3 -B tests/e2e/v27_roles.py pi --host "$(command -v pi)" --node "$(command -v node)"
python3 -B tests/e2e/v27_roles.py agy --authenticated-discovery --host "$(command -v agy)"
```

[常驻检查](../tests/e2e/v27_roles.py)为每个宿主创建临时工程与身份。AGY 单独要求完整的登录态选项。[ACP 会话](../tests/e2e/v27_agy_roles.py)在临时目录发现本次注入的 MCP 目录，只有发现协议可以经过该连接的宿主侧。临时通道另起独立进程，只接收测试凭据。测试驱动在同一 MCP 连接发出结构化权限检查，保持连接跨越撤权、同号换人和守护进程重启。不会给模型发送用户输入，不能证明模型选对了工具、许可弹窗通过或执行中的进程已退出。实际 AGY 单轮调用与首次取消的证据分别见[身份检查方法](verification-harness-m78.zh-CN.md)和[开工基线](verification-m79.zh-CN.md)。

## 2026-12-31 记录

协议边界测试 15 项通过。四个宿主的整批用时 23.19 秒，含协议测试。每组发现负责人 48 项、成员 49 项、受托经理 3 项、个人秘书 20 项。下表的拒绝次数分别统计 MCP 通道拒绝与本机审批拒绝。检查覆盖项目实例、当前任职、交付权限、私有记忆、共享资料、旧身份和仅持启动配置时的越权调用。

| 宿主 | 用时（秒） | MCP 拒绝 | 本机拒绝 | 发布 |
|---|---:|---:|---:|---:|
| Codex 0.180.0 | 0.98 | 21 | 2 | 0 |
| DSH 0.3.0-rc.5 | 7.43 | 21 | 2 | 0 |
| Pi 1.10.0 | 3.73 | 21 | 2 | 0 |
| AGY 1.6.7 | 10.64 | 21 | 2 | 0 |
