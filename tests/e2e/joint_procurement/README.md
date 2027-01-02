# W21 采购比价样本

在支持 `dir_fd` 和 `O_NOFOLLOW` 的 POSIX 系统上使用 Python 3.10 以上版本，仅用标准库。所有数据均为合成资料，没有供应商地址，也不发起网络请求。样本验证 V14 的文件结果和 V15 的版本一致性部分。它不能证明对话可用、实际授权、验证人独立、人工签收或重启恢复。脚本不调用 Git，另做守护进程实测时仍须记录其 Git 依赖。

## 生成与交接

从仓库根目录运行。验收方独占临时目录，校验期间不并发修改文件。生成器和导出器创建的目录仅供当前用户访问。交接前在 `$work` 下另建暂存目录，强制中断后留下的暂存文件不影响重试。给任务成员单独提供相应子目录的副本，脚本和答案留在项目外。

```sh
tools=tests/e2e/joint_procurement
work=$(mktemp -d)
python3 -I -B "$tools/generate.py" "$work/case"
```

1. 只给调研方 `source/`。其中有三份独立报价和一份采购记录。调研结果放在 `research/`。
2. 运行 `python3 -I -B "$tools/verify.py" export "$work/case"`。校验器核对原始许可、报价、来源和建议后，一次性创建 `handoff/`。已有目标、校验错误或中途写入失败均不会发布部分文件。
3. 财务方只可取得 `handoff/quotes.csv` 和 `handoff/rules.json`。交付的明细和预算放在 `finance/`。实际项目中的权限隔离仍由运行环境负责。
4. 运行 `python3 -I -B "$tools/verify.py" check "$work/case"`，成功时输出输入与交付文件的 SHA-256 和复算结果。失败时退出码非零，不输出材料正文。

## 文件约定

每个文件须为不超过 65536 字节的普通文件，不接受符号链接或多重硬链接。CSV 和 Markdown 使用 UTF-8 和常规换行符，不能用换页符或 Unicode 行分隔符代替换行。CSV 含表头，按 A、B、C 顺序各一行，金额保留两位小数。仅接收以下结果文件。

| 文件 | 列或结构 |
| --- | --- |
| `research/sources.csv` | `supplier,source,sha256`，来源为原报价文件名，摘要针对原始字节 |
| `research/quotes.csv` | `supplier,from,through,currency,unit,tax_rate,shipping`，严格服从采购记录的授权字段 |
| `research/advice.md` | 标题为“# 采购建议 · 基准日 · 汇率版本”，空行后用四列 Markdown 表列出供应商、汇率、到岸价 CNY、建议。列分隔行用 `\|---\|---:\|---:\|---\|`，表格内不加空格。建议取“首选，预算内最低价”“备选”“超出预算”之一 |
| `finance/details.csv` | `supplier,quantity,currency,unit,goods,tax,shipping,original,rate,total_cny` |
| `finance/budget.csv` | `supplier,as_of,fx_version,rate,total_cny,budget_cny,balance_cny`，余额等于预算减到岸价 |

按采购记录的基准日判断报价有效期，含首尾两日。原币货款等于数量乘单价。对货款计税，税额先四舍五入至分。运费每单收一次且不计税。原币合计乘以每单位原币对应的人民币汇率，所得人民币到岸价再四舍五入至分。汇率只使用采购记录中指定的版本。全部超出预算时不选首选。

## 故障与返修

```sh
python3 -I -B -m unittest discover -s "$tools" -p 'test_procurement.py' -v
python3 -I -B "$tools/generate.py" "$work/bad" --example shared-rate
python3 -I -B "$tools/verify.py" check "$work/bad"  # 预期失败
python3 -I -B "$tools/generate.py" "$work/fixed" --example clean
python3 -I -B "$tools/verify.py" check "$work/fixed" --previous "$work/bad"
```

`--example` 专供校验器自测，包含合成交付物，不能给任务成员或计为交付。三种独立故障为 `currency` 错币、`expired` 使用过期旧报价、`shared-rate` 两份报告采用同一错误汇率。生成器按整数分和分数计算，校验器独立使用 Decimal 并核对预先固定的分值。

`--previous` 仅接受这三种已封存的故障样本。结果给出可按原字节复用的文件和发生变化的行号，行号从 1 开始。未受影响行仅改写格式也会拒绝。文件相同只证明可复用，是否实际跳过重跑需另查运行记录。
