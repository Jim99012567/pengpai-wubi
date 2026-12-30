# BYVoid/OpenCC（Open Chinese Convert）简繁映射来源与许可证登记

- 登记日期：2026-12-30；维护：鹏派五笔
- 上游仓库：<https://github.com/BYVoid/OpenCC>
- 取用版本：`ver.1.1.9`（commit `556ed22496d650bd0b13b6c163be9814637970ae`）
- 用途：`input.traditional` 繁体输出（简体 → 繁体，OpenCC Standard `s2t`）
- 取用文件：

| 上游文件 | SHA-256 |
|---|---|
| `data/dictionary/STCharacters.txt` | `ed1d268e0ad028511dcf5b0089faed0a980ad332449ec11d481ceefde6879f41` |
| `data/dictionary/STPhrases.txt` | `17fece21a28f3db2dc32397abd73d21ae73261c3f295fa6a3fe64b5e8d8b554b` |
| `LICENSE`（Apache-2.0 全文，存为 `opencc-LICENSE.txt`） | `b534e465949558eec2597b04f5092b5e161236a68dfbfd04d547592ac3964308` |
| `AUTHORS`（存为 `opencc-AUTHORS.txt`） | `cb34e252fa994679bcbfc8355581e821ceda44bd857875e2cfe15b7ec4eec006` |

## 许可证

- **Apache License 2.0**；全文见 `opencc-LICENSE.txt`；版权归 OpenCC 作者与贡献者所有（见 `opencc-AUTHORS.txt`）。
- 按 Apache-2.0 §4 随附许可证与作者文件，并在本文件说明修改内容。

## 本仓库的衍生文件

| 文件 | 内容 | 规模 |
|---|---|---:|
| `data/s2t/s2t.tsv` | 两列 `简体\t繁体`（含单字与多字词）；安装后为 `dict/base_s2t.tsv` | 53,076 条（单字 3,980 / 词组 49,096；词组键长 2–16 字） |

## 对上游数据的修改说明（Apache-2.0 §4(b)）

1. 合并 `STCharacters.txt` 与 `STPhrases.txt` 的数据行（去掉 `#` 注释与空行），按 Unicode 码点升序输出为单文件 TSV；两者键集合无重复。
2. 每个条目只保留上游给出的**首个**目标值（如 `发` → `發`，`头发` → `頭髮`；多候选仅在运行时按 OpenCC `s2t` 的首选规则取第一个），不保留备选值。
3. 多字词优先于单字（最长匹配），未命中词组的单字逐字转换；不引入区域扩展词表（如 `STPhrases_GeneratedFromRegionalPhrases`），不改变非映射字符与标点/空白/ASCII。
4. 加工脚本：`scripts/gen-s2t.py`（输入两个上游文件，输出 `data/s2t/s2t.tsv`，可重跑复现；衍生文件 SHA-256：`e38e883df17c5a0ff4476cd4c4304161e54a3b65a460028411024757fcb85a70`）。

## 统计与样例

- 单字 3,980 条；词组 49,096 条；总 53,076 条；词组键长 min 2 / avg 3.08 / max 16。
- 样例：`头发 → 頭髮`、`后面 → 後面`、`里面 → 裏面`、`干净 → 乾淨`、`关系 → 關係`、`制造 → 製造`、`一只 → 一隻`、`国 → 國`。

## 分发义务

- 随包附带本文件、`opencc-LICENSE.txt`、`opencc-AUTHORS.txt`（安装包 `licenses/` 目录）。
- 修改后的衍生数据继续按 Apache-2.0 分发并标注修改（本文件即说明）。
- 不包含任何第三方输入法数据或素材。

